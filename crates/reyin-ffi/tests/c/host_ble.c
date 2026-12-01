/* Fake-host C ABI harness: host BLE mode without providers or devices.
 * Build (macOS example):
 *   cargo build -p reyin-ffi --no-default-features --features runtime,host-ble
 *   clang -std=c11 -Wall -Wextra -Werror -I crates/reyin-ffi/include \
 *     crates/reyin-ffi/tests/c/host_ble.c -L target/debug -lreyin_ffi -o /tmp/host_ble
 *   DYLD_LIBRARY_PATH=target/debug /tmp/host_ble
 */
#if defined(__APPLE__) && !defined(_DARWIN_C_SOURCE)
#define _DARWIN_C_SOURCE 1
#endif
#if !defined(__APPLE__) && !defined(_DEFAULT_SOURCE)
#define _DEFAULT_SOURCE 1
#endif
#include "reyin.h"
#ifdef NDEBUG
#error "host fake-hardware harness requires active assertions"
#endif
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static ReyinManager *g_manager;
static unsigned g_requests;

static void request(void *host, uint64_t request_id, const char *json, size_t len) {
    (void)host;
    (void)json;
    (void)len;
    if (request_id == 0) {
        return; /* completion-free cancellation envelope */
    }
    ++g_requests;
    /* Host dispatch is default-deny for blocking library operations. */
    assert(reyin_manager_free(g_manager) == 9);
    assert(reyin_ble_host_register(g_manager, NULL, NULL) == 9);
    char *unused = NULL;
    assert(reyin_manager_discover_sync(g_manager, 10, &unused) == 9);
    const char *reply =
        "[{\"id\":\"aa\",\"name\":\"QL\",\"services\":[\"000018f0-0000-1000-8000-00805f9b34fb\"]}]";
    assert(reyin_ble_host_complete(g_manager, request_id, 0, reply, strlen(reply)) == 0);
}

int main(void) {
    char dir[] = "/tmp/reyin-host-XXXXXX";
    assert(mkdtemp(dir));
    char config[512];
    assert(snprintf(config, sizeof config, "{\"data_dir\":\"%s\",\"mode\":\"host-ble\"}", dir) > 0);

    ReyinManager *manager = NULL;
    assert(reyin_manager_new(config, &manager) == 0 && manager);
    g_manager = manager;

    ReyinBleHostVTable vtable = {
        REYIN_BLE_HOST_VTABLE_VERSION,
        sizeof(ReyinBleHostVTable),
        request,
    };
    ReyinBleHostVTable bad = vtable;
    bad.abi_version = 99;
    assert(reyin_ble_host_register(manager, &bad, NULL) == 14);
    struct ShortVtable {
        uint32_t abi_version;
        size_t struct_size;
    } short_vtable = { REYIN_BLE_HOST_VTABLE_VERSION, sizeof(short_vtable) };
    assert(reyin_ble_host_register(manager, (const ReyinBleHostVTable *)&short_vtable, NULL) == 14);
    assert(reyin_ble_host_register(manager, &vtable, NULL) == 0);
    assert(reyin_ble_host_register(manager, &vtable, NULL) == 9);

    char *json = NULL;
    assert(reyin_manager_discover_sync(manager, 1000, &json) == 0);
    assert(json != NULL);
    if (!strstr(json, "aa")) { fprintf(stderr, "discover json: %s\n", json); assert(0); }
    assert(reyin_string_free(json) == 0);
    assert(g_requests >= 1);

    const uint8_t byte = 1;
    assert(reyin_ble_host_on_notify(manager, 999, &byte, 1) == 8);
    assert(reyin_ble_host_on_disconnect(manager, 999) == 8);
    assert(reyin_manager_free(manager) == 0);
    // The core may leave journal entries in the data directory; cleanup is best effort.
    (void)rmdir(dir);
    puts("host_ble fake-host harness: OK");
    return 0;
}
