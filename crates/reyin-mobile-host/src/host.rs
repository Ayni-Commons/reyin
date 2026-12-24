//! [`BridgeHost`]: `reyin_target::NativeHost` over the request table.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use reyin_target::{
    AppPaths, ConfirmRequest, ContentType, ExternalUrl, NativeError, NativeFuture, NativeHost,
    Pending, RequestId, SaveAnswer, SaveName,
};
use serde_json::{Value, json};

use crate::bridge::{self, DEADLINE, HostVtable, RequestKind};

/// The native host of the app, over one [`HostVtable`].
#[derive(Clone)]
pub struct BridgeHost {
    vtable: Arc<HostVtable>,
    deadline: Duration,
}

impl BridgeHost {
    /// A host over `vtable`, or `None` when the table's version is not [`crate::BRIDGE_VERSION`].
    #[must_use]
    pub fn new(vtable: HostVtable) -> Option<Self> {
        Self::with_deadline(vtable, DEADLINE)
    }

    /// As [`BridgeHost::new`] with another deadline for the operations that have one (tests).
    #[must_use]
    pub fn with_deadline(vtable: HostVtable, deadline: Duration) -> Option<Self> {
        (vtable.version == crate::BRIDGE_VERSION).then(|| Self {
            vtable: Arc::new(vtable),
            deadline,
        })
    }

    /// Registers a request and hands it to the native side.
    pub(crate) fn start(
        &self,
        kind: RequestKind,
        body: &Value,
        deadline: Option<Duration>,
    ) -> Request {
        let id = bridge::next_id();
        bridge::register(id, kind);
        send(&self.vtable, id, body);
        if let Some(after) = deadline {
            std::thread::spawn(move || {
                std::thread::sleep(after);
                bridge::expire(id, NativeError::Timeout);
            });
        }
        Request {
            id,
            vtable: Arc::clone(&self.vtable),
            finished: false,
        }
    }
}

impl BridgeHost {
    /// Starts a Bluetooth request: the answer is the native reply, untouched. It has no host
    /// deadline here; the caller bounds it, and dropping the future cancels the request.
    pub(crate) fn ask(&self, body: &Value) -> Answer<Value> {
        Answer {
            request: self.start(RequestKind::Ble, body, None),
            map: Ok,
        }
    }

    /// Tells the native side something it need not answer (a request number nobody waits for).
    pub(crate) fn tell(&self, body: &Value) {
        send(&self.vtable, bridge::next_id(), body);
    }
}

pub(crate) fn send(vtable: &HostVtable, id: u64, body: &Value) {
    let text = body.to_string();
    // SAFETY: `request` was supplied with the table by the native side, which promises it can be
    // called from any thread; `text` is valid for the whole call and `len` is its length.
    #[allow(unsafe_code)]
    unsafe {
        (vtable.request)(vtable.host, id, text.as_ptr(), text.len());
    }
}

/// One request in flight. Dropping it before its answer cancels it on the native side and
/// marks the number abandoned, so a late answer is cleaned up (a picked copy is deleted).
pub(crate) struct Request {
    id: u64,
    vtable: Arc<HostVtable>,
    finished: bool,
}

impl Request {
    fn cancel(&mut self) {
        if !self.finished {
            self.finished = true;
            if bridge::abandon(self.id) {
                send(
                    &self.vtable,
                    bridge::next_id(),
                    &json!({"op": "cancel", "target": self.id}),
                );
            }
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(crate) struct Answer<T> {
    pub(crate) request: Request,
    pub(crate) map: fn(Value) -> Result<T, NativeError>,
}

impl<T> Unpin for Answer<T> {}

impl<T> Future for Answer<T> {
    type Output = Result<T, NativeError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match bridge::poll(self.request.id, cx.waker()) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                self.request.finished = true;
                Poll::Ready(result.and_then(self.map))
            }
        }
    }
}

fn text_of(value: &Value, key: &str) -> Result<String, NativeError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(NativeError::Internal)
}

fn parse_paths(value: Value) -> Result<AppPaths, NativeError> {
    let path = |key: &str| text_of(&value, key).map(PathBuf::from);
    let paths = AppPaths {
        support: path("support")?,
        documents: path("documents")?,
        picks: path("picks")?,
    };
    if [&paths.support, &paths.documents, &paths.picks]
        .iter()
        .any(|p| !p.is_absolute())
    {
        return Err(NativeError::Internal);
    }
    bridge::set_picks(paths.picks.clone());
    Ok(paths)
}

fn parse_pick(value: Value) -> Result<Option<PathBuf>, NativeError> {
    match value.get("path") {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(PathBuf::from(s))),
        Some(_) => Err(NativeError::Internal),
    }
}

fn parse_yes(value: Value) -> Result<bool, NativeError> {
    value
        .get("yes")
        .and_then(Value::as_bool)
        .ok_or(NativeError::Internal)
}

/// The answer to a save. The name is untrusted display text: one that breaks the [`SaveName`]
/// rules is dropped, and the save still counts.
fn parse_save(value: Value) -> Result<SaveAnswer, NativeError> {
    let saved = value
        .get("saved")
        .and_then(Value::as_bool)
        .ok_or(NativeError::Internal)?;
    if !saved {
        return Ok(SaveAnswer::Closed);
    }
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .and_then(SaveName::new)
        .map(|name| name.as_str().to_owned());
    Ok(SaveAnswer::Saved { name })
}

fn parse_unit(_: Value) -> Result<(), NativeError> {
    Ok(())
}

fn type_name(kind: ContentType) -> &'static str {
    match kind {
        ContentType::LabelJson => "label_json",
        ContentType::Csv => "csv",
        ContentType::Png => "png",
        ContentType::Jpeg => "jpeg",
    }
}

impl NativeHost for BridgeHost {
    fn paths(&self) -> NativeFuture<'_, Result<AppPaths, NativeError>> {
        let request = self.start(
            RequestKind::Paths,
            &json!({"op": "paths"}),
            Some(self.deadline),
        );
        Box::pin(Answer {
            request,
            map: parse_paths,
        })
    }

    fn pick_file(
        &self,
        types: &[ContentType],
    ) -> Pending<'_, Result<Option<PathBuf>, NativeError>> {
        let names: Vec<&str> = types.iter().copied().map(type_name).collect();
        let request = self.start(
            RequestKind::PickFile,
            &json!({"op": "pick_file", "types": names}),
            None,
        );
        Pending {
            id: RequestId::new(request.id),
            answer: Box::pin(Answer {
                request,
                map: parse_pick,
            }),
        }
    }

    fn confirm(&self, request: &ConfirmRequest) -> Pending<'_, Result<bool, NativeError>> {
        let body = json!({
            "op": "confirm",
            "title": request.title(),
            "text": request.text(),
            "confirm": request.confirm_word(),
            "cancel": request.cancel_word(),
        });
        let request = self.start(RequestKind::Confirm, &body, None);
        Pending {
            id: RequestId::new(request.id),
            answer: Box::pin(Answer {
                request,
                map: parse_yes,
            }),
        }
    }

    fn cancel(&self, id: RequestId) {
        // An unknown or finished request is ignored (`abandon` finds nothing).
        if bridge::abandon(id.get()) {
            send(
                &self.vtable,
                bridge::next_id(),
                &json!({"op": "cancel", "target": id.get()}),
            );
        }
    }

    fn open_url(&self, url: &ExternalUrl) -> NativeFuture<'_, Result<(), NativeError>> {
        let request = self.start(
            RequestKind::OpenUrl,
            &json!({"op": "open_url", "url": url.as_str()}),
            Some(self.deadline),
        );
        Box::pin(Answer {
            request,
            map: parse_unit,
        })
    }

    fn save_file(
        &self,
        source: &Path,
        name: &SaveName,
    ) -> Pending<'_, Result<SaveAnswer, NativeError>> {
        // The native side copies this file out, so it must be one of ours: a regular file
        // directly inside the picks folder. Anything else never leaves Rust.
        let path = source.to_str().filter(|_| bridge::is_pick(source));
        let Some(path) = path else {
            // Request number 0 is never minted, so a cancel of it finds nothing.
            return Pending {
                id: RequestId::new(0),
                answer: Box::pin(async { Err(NativeError::Internal) }),
            };
        };
        let body = json!({"op": "save_file", "path": path, "name": name.as_str()});
        let request = self.start(RequestKind::SaveFile, &body, None);
        Pending {
            id: RequestId::new(request.id),
            answer: Box::pin(Answer {
                request,
                map: parse_save,
            }),
        }
    }

    fn leave(&self) {
        self.tell(&json!({"op": "leave"}));
    }

    fn system_bars(&self, page_rgb: u32) {
        // The three bytes only: the native side reads a colour, whatever the number was.
        self.tell(&json!({"op": "bars", "rgb": page_rgb & 0x00FF_FFFF}));
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::task::Waker;

    /// What the fake native side was asked, in order.
    #[derive(Default)]
    struct Script(Mutex<Vec<(u64, Value)>>);

    unsafe extern "C" fn record(host: *mut c_void, id: u64, json: *const u8, len: usize) {
        // SAFETY: the tests pass a live `Script` as `host` and the bridge passes `len` bytes.
        let script = unsafe { &*(host as *const Script) };
        let bytes = unsafe { std::slice::from_raw_parts(json, len) };
        let value = serde_json::from_slice(bytes).expect("the bridge sends JSON");
        script.0.lock().expect("script").push((id, value));
    }

    fn host(script: &Script, deadline: Duration) -> BridgeHost {
        BridgeHost::with_deadline(
            HostVtable {
                version: crate::BRIDGE_VERSION,
                host: std::ptr::from_ref(script) as *mut c_void,
                request: record,
            },
            deadline,
        )
        .expect("a current table")
    }

    fn poll_once<F: Future + Unpin>(f: &mut F) -> Poll<F::Output> {
        Pin::new(f).poll(&mut Context::from_waker(Waker::noop()))
    }

    fn answer(id: u64, status: i32, text: &str) {
        // SAFETY: the pointer and length describe `text`, which outlives the call.
        #[allow(unsafe_code)]
        unsafe {
            crate::reyin_host_complete(id, status, text.as_ptr(), text.len());
        }
    }

    fn last_id(script: &Script) -> u64 {
        script
            .0
            .lock()
            .expect("script")
            .last()
            .expect("a request")
            .0
    }

    #[test]
    fn an_old_table_version_is_refused() {
        let table = HostVtable {
            version: 0,
            host: std::ptr::null_mut(),
            request: record,
        };
        assert!(BridgeHost::new(table).is_none());
    }

    #[test]
    fn the_folders_come_back_and_must_be_absolute() {
        // A good answer sets the process-wide picks folder, so this runs with the picks tests.
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let host = host(&script, DEADLINE);
        let mut paths = host.paths();
        assert!(poll_once(&mut paths).is_pending());
        let id = last_id(&script);
        let text = json!({"support": abs("/a/s"), "documents": abs("/a/d"), "picks": abs("/a/p")});
        answer(id, 0, &text.to_string());
        let got = poll_once(&mut paths);
        assert!(matches!(got, Poll::Ready(Ok(p)) if p.picks == abs("/a/p")));

        let mut relative = host.paths();
        let _ = poll_once(&mut relative);
        let text = json!({"support": "s", "documents": abs("/d"), "picks": abs("/p")});
        answer(last_id(&script), 0, &text.to_string());
        assert!(matches!(
            poll_once(&mut relative),
            Poll::Ready(Err(NativeError::Internal))
        ));
    }

    #[test]
    fn request_numbers_are_never_reused() {
        let script = Script::default();
        let host = host(&script, DEADLINE);
        let a = host.open_url(&ExternalUrl::parse("https://example.org/").expect("url"));
        let b = host.open_url(&ExternalUrl::parse("https://example.org/").expect("url"));
        let ids: Vec<u64> = script
            .0
            .lock()
            .expect("script")
            .iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids[0] < ids[1]);
        drop((a, b));
    }

    #[test]
    fn a_paths_call_that_never_answers_times_out() {
        let script = Script::default();
        let host = host(&script, Duration::from_millis(30));
        let mut paths = host.paths();
        assert!(poll_once(&mut paths).is_pending());
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(
            poll_once(&mut paths),
            Poll::Ready(Err(NativeError::Timeout))
        ));
    }

    #[test]
    fn a_native_failure_is_a_fixed_category_and_a_long_reply_is_refused() {
        let script = Script::default();
        let host = host(&script, DEADLINE);
        let types = [ContentType::LabelJson];
        let mut pick = host.pick_file(&types);
        let _ = poll_once(&mut pick.answer);
        answer(pick.id.get(), 4, "secret native text");
        assert!(matches!(
            poll_once(&mut pick.answer),
            Poll::Ready(Err(NativeError::Permission))
        ));

        let mut pick = host.pick_file(&types);
        let _ = poll_once(&mut pick.answer);
        let long = "x".repeat(crate::MAX_REPLY_BYTES + 1);
        answer(pick.id.get(), 0, &long);
        assert!(matches!(
            poll_once(&mut pick.answer),
            Poll::Ready(Err(NativeError::Internal))
        ));
    }

    #[test]
    fn the_confirmation_text_reaches_the_native_side_and_only_a_yes_is_a_yes() {
        let script = Script::default();
        let host = host(&script, DEADLINE);
        let request =
            ConfirmRequest::new("Print", "Print 2 labels?", "Print", "Cancel").expect("ok");
        let mut ask = host.confirm(&request);
        let _ = poll_once(&mut ask.answer);
        let sent = script
            .0
            .lock()
            .expect("script")
            .last()
            .cloned()
            .expect("sent");
        assert_eq!(sent.1["op"], "confirm");
        assert_eq!(sent.1["text"], "Print 2 labels?");
        answer(sent.0, 0, r#"{"yes":false}"#);
        assert!(matches!(poll_once(&mut ask.answer), Poll::Ready(Ok(false))));

        let mut ask = host.confirm(&request);
        let _ = poll_once(&mut ask.answer);
        answer(ask.id.get(), 0, r#"{"yes":"true"}"#);
        // Anything but a JSON boolean is not a yes.
        assert!(matches!(
            poll_once(&mut ask.answer),
            Poll::Ready(Err(NativeError::Internal))
        ));
    }

    /// The picks folder is process-wide state of the bridge, so these tests run one at a time.
    static PICKS_LOCK: Mutex<()> = Mutex::new(());

    /// `path` as an absolute path where the tests run: `/a/s` has no drive, so on Windows it is
    /// relative and the bridge would rightly refuse it.
    fn abs(path: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{path}"))
        } else {
            PathBuf::from(path)
        }
    }

    fn picks_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reyin-host-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("folder");
        dir.canonicalize().expect("canonical")
    }

    /// Tells the bridge where the picks folder is, as `paths` does.
    fn set_picks_through_paths(script: &Script, folder: &std::path::Path) {
        let host = host(script, DEADLINE);
        let mut paths = host.paths();
        let _ = poll_once(&mut paths);
        let text =
            json!({"support": abs("/s"), "documents": abs("/d"), "picks": folder}).to_string();
        answer(last_id(script), 0, &text);
        assert!(matches!(poll_once(&mut paths), Poll::Ready(Ok(_))));
    }

    #[test]
    fn a_picker_answer_after_the_asker_was_dropped_deletes_its_copy() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("late");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let copy = folder.join("late.reyin.json");
        std::fs::write(&copy, "{}").expect("copy");

        let pick = host.pick_file(&[ContentType::LabelJson]);
        let id = pick.id.get();
        drop(pick);
        // The drop told the native side to dismiss the picker.
        let cancels: Vec<Value> = script
            .0
            .lock()
            .expect("script")
            .iter()
            .filter(|r| r.1["op"] == "cancel" && r.1["target"] == id)
            .map(|r| r.1.clone())
            .collect();
        assert_eq!(cancels.len(), 1);
        answer(id, 0, &json!({"path": copy}).to_string());
        assert!(!copy.exists(), "the late copy is deleted");
    }

    #[test]
    fn a_cancelled_request_answers_cancelled_and_its_late_copy_is_deleted() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("cancel");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let copy = folder.join("cancelled.csv");
        std::fs::write(&copy, "a,b").expect("copy");

        let mut pick = host.pick_file(&[ContentType::Csv]);
        let _ = poll_once(&mut pick.answer);
        host.cancel(pick.id);
        assert!(matches!(
            poll_once(&mut pick.answer),
            Poll::Ready(Err(NativeError::Cancelled))
        ));
        answer(pick.id.get(), 0, &json!({"path": copy}).to_string());
        assert!(!copy.exists());
    }

    #[test]
    fn a_late_answer_outside_the_picks_folder_deletes_nothing() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("outside");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let other = picks_folder("elsewhere").join("keep.csv");
        std::fs::write(&other, "a").expect("file");

        let pick = host.pick_file(&[ContentType::Csv]);
        let id = pick.id.get();
        drop(pick);
        answer(id, 0, &json!({"path": other}).to_string());
        assert!(
            other.exists(),
            "a file outside the picks folder is never deleted"
        );
    }

    #[test]
    fn a_second_answer_after_the_first_deletes_its_own_copy_but_not_the_first() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("twice");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let first = folder.join("first.csv");
        let second = folder.join("second.csv");
        std::fs::write(&first, "a").expect("first");
        std::fs::write(&second, "b").expect("second");

        let mut pick = host.pick_file(&[ContentType::Csv]);
        let _ = poll_once(&mut pick.answer);
        let id = pick.id.get();
        answer(id, 0, &json!({"path": first}).to_string());
        // A repeated answer naming the same file must not remove what the first one delivered.
        answer(id, 0, &json!({"path": first}).to_string());
        assert!(first.exists());
        // A different copy in a repeated answer is deleted: nobody will read it.
        answer(id, 0, &json!({"path": second}).to_string());
        assert!(!second.exists());
        assert!(first.exists());
        assert!(matches!(poll_once(&mut pick.answer), Poll::Ready(Ok(_))));
    }

    #[test]
    fn a_late_copy_in_a_folder_below_the_picks_folder_is_not_deleted() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("exact");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let below = folder.join("below");
        std::fs::create_dir_all(&below).expect("folder");
        let file = below.join("keep.csv");
        std::fs::write(&file, "a").expect("file");

        let pick = host.pick_file(&[ContentType::Csv]);
        let id = pick.id.get();
        drop(pick);
        answer(id, 0, &json!({"path": file}).to_string());
        assert!(file.exists(), "only the picks folder itself is cleaned");
    }

    #[cfg(unix)]
    #[test]
    fn a_late_answer_naming_a_link_deletes_nothing() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("link");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let target = picks_folder("link-target").join("keep.txt");
        std::fs::write(&target, "a").expect("file");
        let link = folder.join("link.csv");
        std::os::unix::fs::symlink(&target, &link).expect("link");

        let pick = host.pick_file(&[ContentType::Csv]);
        let id = pick.id.get();
        drop(pick);
        answer(id, 0, &json!({"path": link}).to_string());
        assert!(target.exists());
    }

    /// A temporary file in the picks folder, as the editor writes it before a save.
    fn outgoing(folder: &std::path::Path, name: &str) -> PathBuf {
        let file = folder.join(name);
        std::fs::write(&file, "{}").expect("outgoing copy");
        file
    }

    fn name(text: &str) -> SaveName {
        SaveName::new(text).expect("a valid name")
    }

    fn sent_count(script: &Script) -> usize {
        script.0.lock().expect("script").len()
    }

    #[test]
    fn a_save_sends_the_copy_and_the_name_and_answers_saved_or_closed() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("save");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let file = outgoing(&folder, "out.reyin.json");

        let mut save = host.save_file(&file, &name("a.reyin.json"));
        assert!(poll_once(&mut save.answer).is_pending());
        let sent = script
            .0
            .lock()
            .expect("script")
            .last()
            .cloned()
            .expect("sent");
        assert_eq!(sent.0, save.id.get());
        assert_eq!(sent.1["op"], "save_file");
        assert_eq!(sent.1["path"], json!(file));
        assert_eq!(sent.1["name"], "a.reyin.json");
        answer(sent.0, 0, r#"{"saved":true,"name":"b.reyin.json"}"#);
        assert_eq!(
            poll_once(&mut save.answer),
            Poll::Ready(Ok(SaveAnswer::Saved {
                name: Some("b.reyin.json".to_owned())
            }))
        );

        let mut closed = host.save_file(&file, &name("a.reyin.json"));
        let _ = poll_once(&mut closed.answer);
        answer(closed.id.get(), 0, r#"{"saved":false}"#);
        assert_eq!(
            poll_once(&mut closed.answer),
            Poll::Ready(Ok(SaveAnswer::Closed))
        );
        assert!(
            file.exists(),
            "the editor owns the copy; the host never deletes it"
        );
    }

    #[test]
    fn a_saved_answer_with_a_bad_name_still_counts_without_the_name() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("save-name");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let file = outgoing(&folder, "out.json");
        let long = "n".repeat(reyin_target::MAX_SAVE_NAME_BYTES + 1);
        let bad_names = [
            json!("a/b"),
            json!("a\u{202E}b"),
            json!("a\u{7}b"),
            json!(""),
            json!(long),
            json!(7),
            json!(null),
        ];
        for bad in bad_names {
            let mut save = host.save_file(&file, &name("a.json"));
            let _ = poll_once(&mut save.answer);
            answer(
                save.id.get(),
                0,
                &json!({"saved": true, "name": bad}).to_string(),
            );
            assert_eq!(
                poll_once(&mut save.answer),
                Poll::Ready(Ok(SaveAnswer::Saved { name: None })),
                "{bad}"
            );
        }
        // No name at all is the same.
        let mut save = host.save_file(&file, &name("a.json"));
        let _ = poll_once(&mut save.answer);
        answer(save.id.get(), 0, r#"{"saved":true}"#);
        assert_eq!(
            poll_once(&mut save.answer),
            Poll::Ready(Ok(SaveAnswer::Saved { name: None }))
        );
        // Anything but a boolean for `saved` is not an answer.
        let mut save = host.save_file(&file, &name("a.json"));
        let _ = poll_once(&mut save.answer);
        answer(save.id.get(), 0, r#"{"saved":"true"}"#);
        assert_eq!(
            poll_once(&mut save.answer),
            Poll::Ready(Err(NativeError::Internal))
        );
    }

    #[test]
    fn a_save_answered_twice_keeps_the_first_answer() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("save-twice");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let file = outgoing(&folder, "out.json");

        let mut save = host.save_file(&file, &name("a.json"));
        let _ = poll_once(&mut save.answer);
        answer(save.id.get(), 0, r#"{"saved":false}"#);
        answer(save.id.get(), 0, r#"{"saved":true,"name":"later.json"}"#);
        assert_eq!(
            poll_once(&mut save.answer),
            Poll::Ready(Ok(SaveAnswer::Closed))
        );
        assert!(file.exists());
    }

    #[test]
    fn a_dropped_save_sends_one_cancel_and_a_late_answer_changes_nothing() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("save-drop");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let file = outgoing(&folder, "out.json");

        let save = host.save_file(&file, &name("a.json"));
        let id = save.id.get();
        drop(save);
        let cancels = script
            .0
            .lock()
            .expect("script")
            .iter()
            .filter(|r| r.1["op"] == "cancel" && r.1["target"] == id)
            .count();
        assert_eq!(cancels, 1);
        let before = sent_count(&script);
        // The native side may still answer before it sees the cancel. Only a picker's late
        // answer names a copy to delete: a path here must not cost the person the file.
        let late = serde_json::json!({"saved": true, "name": "a.json", "path": file});
        answer(id, 0, &late.to_string());
        assert_eq!(sent_count(&script), before, "nothing more is sent");
        assert!(file.exists(), "the late answer deletes nothing here");
        // A cancel after the answer finds nothing to cancel.
        host.cancel(RequestId::new(id));
        assert_eq!(sent_count(&script), before);
    }

    #[test]
    fn a_save_source_outside_the_picks_folder_is_refused_and_nothing_is_sent() {
        let _one = PICKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = Script::default();
        let folder = picks_folder("save-source");
        set_picks_through_paths(&script, &folder);
        let host = host(&script, DEADLINE);
        let elsewhere = outgoing(&picks_folder("save-elsewhere"), "other.json");
        let below = folder.join("below");
        std::fs::create_dir_all(&below).expect("folder");
        let nested = outgoing(&below, "nested.json");
        let climbing = folder.join("below").join("..").join("..").join("x");
        let missing = folder.join("missing.json");
        #[cfg_attr(not(unix), allow(unused_mut, reason = "the link case is Unix only"))]
        let mut refused = vec![
            elsewhere,
            nested,
            climbing,
            missing,
            folder.clone(),
            PathBuf::from("relative.json"),
        ];
        #[cfg(unix)]
        {
            let target = outgoing(&picks_folder("save-link-target"), "real.json");
            let link = folder.join("link.json");
            std::os::unix::fs::symlink(&target, &link).expect("link");
            refused.push(link);
        }
        let before = sent_count(&script);
        for source in refused {
            let mut save = host.save_file(&source, &name("a.json"));
            assert_eq!(
                poll_once(&mut save.answer),
                Poll::Ready(Err(NativeError::Internal)),
                "{source:?}"
            );
        }
        assert_eq!(
            sent_count(&script),
            before,
            "no request reached the native side"
        );
    }

    #[test]
    fn leaving_sends_one_request_nobody_waits_for() {
        let script = Script::default();
        let host = host(&script, DEADLINE);
        host.leave();
        let sent = script
            .0
            .lock()
            .expect("script")
            .last()
            .cloned()
            .expect("sent");
        assert_eq!(sent.1, json!({"op": "leave"}));
        // An answer anyway is ignored.
        answer(sent.0, 0, "{}");
    }

    /// The page's colour goes to the native side as one request nobody waits for, and only its
    /// three colour bytes.
    #[test]
    fn the_page_colour_is_sent_as_one_request_nobody_waits_for() {
        let script = Script::default();
        let host = host(&script, DEADLINE);
        host.system_bars(0x0B_13_1C);
        host.system_bars(0xFF_F6_F4_ED);
        let sent = script.0.lock().expect("script").clone();
        let bodies: Vec<_> = sent.iter().rev().take(2).map(|s| s.1.clone()).collect();
        assert_eq!(bodies[1], json!({"op": "bars", "rgb": 0x0B_13_1C}));
        assert_eq!(bodies[0], json!({"op": "bars", "rgb": 0xF6_F4_ED}));
    }

    #[test]
    fn a_reply_from_an_unknown_request_is_ignored() {
        answer(u64::MAX, 0, "{}");
        answer(u64::MAX, 3, "");
    }
}
