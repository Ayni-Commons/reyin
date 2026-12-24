//! The Android native host: the Kotlin object `net.reyin.host.ReyinHost` (sources in
//! `packaging/android/ReyinHost/`, compiled into the app by `packaging/android/build.sh`), reached
//! through JNI.
//!
//! Rust calls `ReyinHost.request(activity, id, json)`; Kotlin answers once through the native
//! method `ReyinHost.complete(id, status, json)` below, on any thread. The Back button comes the
//! other way, through `ReyinHost.back()`, on the main thread, and so do Bluetooth notifications
//! and lost links, through `ReyinHost.notify` and `ReyinHost.linkDown`.
//!
//! References and threads. The Java VM, the activity and the Kotlin class are taken once, by
//! [`android_vtable`], and kept as global references for the life of the process (the framework
//! ends the process when Android destroys the activity, so there is never a second one). A request
//! may come from any thread: the editor's, the one that drops a request (its cancel) or a
//! Bluetooth caller. Each thread is attached to the VM the first time it asks, as a daemon thread
//! that is detached when it ends, and every call runs inside a local frame of its own, so no local
//! reference outlives its call however many requests a long-lived thread makes.

use std::ffi::c_void;
use std::sync::OnceLock;

use jni::errors::{Error, Result};
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JValue};
use jni::sys::{jboolean, jbyte, jint, jlong};
use jni::{JNIEnv, JavaVM};

use crate::bridge::{self, copy_length};
use crate::{BRIDGE_VERSION, HostVtable, MAX_REPLY_BYTES};

/// The Kotlin object Rust calls, and the signature of its one entry.
const KOTLIN_CLASS: &str = "net.reyin.host.ReyinHost";
const REQUEST_SIGNATURE: &str = "(Landroid/app/Activity;J[B)V";

/// The status Rust records when the Kotlin side cannot be reached or answers out of bounds.
const INTERNAL: i32 = 6;

struct Java {
    vm: JavaVM,
    activity: GlobalRef,
    class: GlobalRef,
}

static JAVA: OnceLock<Java> = OnceLock::new();

/// The vtable of the Kotlin host. Call it once, from `main`, before the window opens: it finds the
/// Kotlin class with the activity's class loader (the thread `main` runs on only sees the system
/// classes), so it must run while the framework's Android context is set.
///
/// # Errors
///
/// A sentence when the Java VM, the activity or the Kotlin class cannot be reached.
pub fn android_vtable() -> std::result::Result<HostVtable, String> {
    if JAVA.get().is_none() {
        let java = connect().map_err(|e| format!("the Kotlin host cannot be reached ({e})"))?;
        // A second caller racing this one keeps the first set of references; both are the same.
        let _ = JAVA.set(java);
    }
    #[cfg(feature = "bridge-stress")]
    stress();
    Ok(HostVtable {
        version: BRIDGE_VERSION,
        host: std::ptr::null_mut(),
        request,
    })
}

fn connect() -> Result<Java> {
    let context = ndk_context::android_context();
    // SAFETY: the framework (tao) stores the process's Java VM in the Android context before
    // `main` runs, and the VM lives as long as the process.
    #[allow(unsafe_code)]
    let vm = unsafe { JavaVM::from_raw(context.vm().cast()) }?;
    let (activity, class) = {
        let mut env = vm.attach_current_thread_as_daemon()?;
        // SAFETY: the context's object is a global reference to the activity that the framework
        // keeps until the activity is destroyed, which ends the process. It is only read here, to
        // take a global reference of our own; `JObject` never deletes what it wraps.
        #[allow(unsafe_code)]
        let activity = unsafe { JObject::from_raw(context.context().cast()) };
        let found = env.with_local_frame(8, |env| -> Result<(GlobalRef, GlobalRef)> {
            let loader = env
                .call_method(
                    &activity,
                    "getClassLoader",
                    "()Ljava/lang/ClassLoader;",
                    &[],
                )?
                .l()?;
            let name = env.new_string(KOTLIN_CLASS)?;
            let class = env
                .call_method(
                    &loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            Ok((env.new_global_ref(&activity)?, env.new_global_ref(class)?))
        });
        clear_exception(&mut env);
        found?
    };
    Ok(Java {
        vm,
        activity,
        class,
    })
}

/// A Java exception never stays pending on a thread that leaves Rust's call: the next JNI call
/// on it would be undefined.
fn clear_exception(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(true) {
        let _ = env.exception_clear();
    }
}

/// The vtable's `request`: hands request `id` to Kotlin. Kotlin answers through `complete`; when
/// it cannot be called, or throws, Rust records `Internal` itself (a later answer from Kotlin then
/// finds a finished request and changes nothing).
#[allow(unsafe_code)]
unsafe extern "C" fn request(_host: *mut c_void, id: u64, json: *const u8, len: usize) {
    let bytes: &[u8] = if json.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: the caller (`host::send`) passes `len` readable bytes valid for this call.
        unsafe { std::slice::from_raw_parts(json, len) }
    };
    if call(id, bytes).is_err() {
        bridge::complete(id, INTERNAL, &[]);
    }
}

fn call(id: u64, bytes: &[u8]) -> Result<()> {
    let java = JAVA.get().ok_or(Error::NullPtr("the Kotlin host"))?;
    let mut env = java.vm.attach_current_thread_as_daemon()?;
    let sent = env.with_local_frame(4, |env| -> Result<()> {
        let array = env.byte_array_from_slice(bytes)?;
        env.call_static_method(
            &java.class,
            "request",
            REQUEST_SIGNATURE,
            &[
                JValue::Object(java.activity.as_obj()),
                // Request numbers start at 1 and count up, so they fit a Java `long`.
                JValue::Long(id as jlong),
                JValue::Object(&array),
            ],
        )?;
        Ok(())
    });
    clear_exception(&mut env);
    sent
}

/// Test builds only (`packaging/android/build.sh --bridge-stress`): sends 10,000 `paths` requests
/// from the launching thread through the real JNI path, before the window opens, and logs how
/// many reached Kotlin. A long-lived thread that leaked one local reference per call would fill
/// its local reference table; Android's checked JNI (on in debuggable apps) reports that in the
/// log. Kotlin's answers name request numbers nobody waits for, so they are dropped.
#[cfg(feature = "bridge-stress")]
fn stress() {
    const COUNT: usize = 10_000;
    let reached = (0..COUNT)
        .filter(|_| call(bridge::next_id(), br#"{"op":"paths"}"#).is_ok())
        .count();
    eprintln!("Reyin bridge stress: {reached} of {COUNT} paths requests reached Kotlin");
}

/// Kotlin's answer to request `id`: status 0 is success with `json` as UTF-8 JSON text; any other
/// status is a fixed category and the text is ignored. The array's length is checked before a
/// byte is copied: a negative or oversized one is recorded as `Internal` and never read. A null
/// array is an empty answer.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_net_reyin_host_ReyinHost_complete<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    id: jlong,
    status: jint,
    json: JByteArray<'local>,
) {
    // A number Rust never minted (a negative one included) finds no request and is ignored.
    let id = id as u64;
    match read_array(&mut env, &json) {
        Some(bytes) => bridge::complete(id, status, &bytes),
        None => {
            clear_exception(&mut env);
            bridge::complete(id, INTERNAL, &[]);
        }
    }
}

/// The Back button, from the Android main thread: `true` when the editor has a listener (it then
/// closes something or moves the app to the background), `false` when it has none (Kotlin moves
/// the app to the background itself). It carries no data, and the listener only queues a message
/// and returns, so this never waits for the editor.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_net_reyin_host_ReyinHost_back<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jboolean {
    jboolean::from(bridge::back())
}

/// A Bluetooth notification of connection `token`, from the Android main looper. The rules are
/// those of the C entry `reyin_host_notify`: the array's length is checked against the payload
/// limit, and the token must be a live link, before a byte is copied; anything else is dropped
/// unread. Nothing here blocks.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_net_reyin_host_ReyinHost_notify<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    token: jlong,
    data: JByteArray<'local>,
) {
    if data.is_null() {
        return;
    }
    let Ok(length) = env.get_array_length(&data) else {
        return clear_exception(&mut env);
    };
    // A negative token is one Rust never minted: as `u64` it names no link.
    crate::ble::take_notification(token as u64, length, |count| {
        let mut buffer: Vec<jbyte> = vec![0; count];
        env.get_byte_array_region(&data, 0, &mut buffer).ok()?;
        Some(buffer.into_iter().map(|byte| byte as u8).collect())
    });
    clear_exception(&mut env);
}

/// The link of connection `token` went down on its own (the device left, or Bluetooth went
/// off), from the Android main looper. An unknown or already ended token is ignored.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_net_reyin_host_ReyinHost_linkDown<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    token: jlong,
) {
    crate::reyin_host_disconnected(token as u64);
}

fn read_array(env: &mut JNIEnv, array: &JByteArray) -> Option<Vec<u8>> {
    if array.is_null() {
        return Some(Vec::new());
    }
    let length = copy_length(env.get_array_length(array).ok()?, MAX_REPLY_BYTES)?;
    let mut buffer: Vec<jbyte> = vec![0; length];
    env.get_byte_array_region(array, 0, &mut buffer).ok()?;
    Some(buffer.into_iter().map(|byte| byte as u8).collect())
}
