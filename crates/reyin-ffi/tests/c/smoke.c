/* Simulator-only C/C++ ABI smoke. Never constructs system providers. */
#include "reyin.h"
#ifdef NDEBUG
#error "ABI smoke requires active assertions"
#endif
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static void json_path(const char *input, char *out, size_t capacity) {
    size_t n = 0;
    for (; *input; ++input) {
        assert((unsigned char)*input >= 32);
        assert(n + 3 < capacity);
        if (*input == '\\' || *input == '"') out[n++] = '\\';
        out[n++] = *input;
    }
    out[n] = 0;
}
int main(int argc, char **argv) {
    assert(argc == 3);
    char escaped[4096], config[8192];
    json_path(argv[1], escaped, sizeof escaped);
    assert(snprintf(config, sizeof config, "{\"data_dir\":\"%s\",\"mode\":\"simulator\"}", escaped) > 0);
    ReyinManager *manager = NULL;
    assert(reyin_manager_new(config, &manager) == 0 && manager);
    char *json = NULL;
    assert(reyin_manager_discover_sync(manager, 100, &json) == 0);
    const char *begin = strstr(json, "\"id\":\""); assert(begin); begin += 6;
    const char *end = strchr(begin, '"'); assert(end && !memchr(begin, '\\', (size_t)(end-begin)));
    char id[512]; size_t id_len = (size_t)(end-begin); assert(id_len < sizeof id);
    memcpy(id, begin, id_len); id[id_len] = 0;
    assert(reyin_string_free(json) == 0);
    ReyinPrinter *printer = NULL;
    assert(reyin_manager_printer(manager, id, &printer) == 0 && printer);
    assert(reyin_job_free((ReyinJob *)printer) == 14);
    assert(reyin_printer_capabilities_json(printer, &json) == 0);
    assert(strstr(json, "\"maxWidth\":")); assert(reyin_string_free(json) == 0);
    FILE *file = fopen(argv[2], "rb"); assert(file);
    assert(fseek(file, 0, SEEK_END) == 0); long length = ftell(file); assert(length > 0 && length < 67108864);
    rewind(file); uint8_t *data = (uint8_t *)malloc((size_t)length); assert(data);
    assert(fread(data, 1, (size_t)length, file) == (size_t)length); fclose(file);
    ReyinJob *job = NULL;
    assert(reyin_printer_submit_sync(printer, "{\"format\":\"png\"}", data, (size_t)length,
        "{\"copies\":3,\"mediaSize\":{\"width\":20000,\"length\":10000}}", &job) == 0 && job);
    memset(data, 0, (size_t)length); free(data);
    assert(reyin_job_wait_sync(job, &json) == 0);
    assert(strstr(json, "\"state\":\"completed\"")); assert(strstr(json, "\"labelsConfirmed\":3"));
    assert(reyin_manager_free(manager) == 0);
    assert(strstr(json, "\"labelsConfirmed\":3")); assert(reyin_string_free(json) == 0);
    assert(reyin_job_free(job) == 14); assert(reyin_printer_free(printer) == 14);
    assert(reyin_manager_free(manager) == 14);
    puts("simulator C ABI: 3 labels confirmed; stale handles rejected");
    return 0;
}
