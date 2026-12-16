/* C ABI example: print a template with two data-merge records on the simulator.
 *
 * Usage: print_template <data-dir> <template.json>
 * Built and run by scripts/run-c-harness.sh. Uses only the public header (reyin.h). */
#include "reyin.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call)                                                          \
    do {                                                                     \
        int32_t code_ = (call);                                              \
        if (code_ != 0) {                                                    \
            fprintf(stderr, "%s failed with code %d\n", #call, (int)code_);  \
            return 1;                                                        \
        }                                                                    \
    } while (0)

/* Read a whole file into a NUL-terminated buffer; NULL on failure. */
static char *read_file(const char *path) {
    FILE *file = fopen(path, "rb");
    if (!file) return NULL;
    fseek(file, 0, SEEK_END);
    long length = ftell(file);
    rewind(file);
    char *text = length > 0 ? (char *)malloc((size_t)length + 1) : NULL;
    if (text && fread(text, 1, (size_t)length, file) == (size_t)length) {
        text[length] = 0;
    } else {
        free(text);
        text = NULL;
    }
    fclose(file);
    return text;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: %s <data-dir> <template.json>\n", argv[0]);
        return 2;
    }
    char config[4096];
    snprintf(config, sizeof config, "{\"data_dir\":\"%s\",\"mode\":\"simulator\"}", argv[1]);
    char *template_json = read_file(argv[2]);
    if (!template_json) return 1;

    ReyinManager *manager = NULL;
    CHECK(reyin_manager_new(config, &manager));
    char *json = NULL;
    CHECK(reyin_manager_discover_sync(manager, 100, &json));
    /* The printer list is JSON; take the first "id" (a simulator id has no escapes). */
    const char *begin = strstr(json, "\"id\":\"");
    if (!begin) return 1;
    begin += 6;
    const char *end = strchr(begin, '"');
    char id[512];
    size_t id_len = end ? (size_t)(end - begin) : sizeof id;
    if (id_len >= sizeof id) return 1;
    memcpy(id, begin, id_len);
    id[id_len] = 0;
    CHECK(reyin_string_free(json));

    ReyinPrinter *printer = NULL;
    CHECK(reyin_manager_printer(manager, id, &printer));

    /* A structured descriptor: the template and one record per label, no separate bytes. */
    size_t capacity = strlen(template_json) + 256;
    char *descriptor = (char *)malloc(capacity);
    if (!descriptor) return 1;
    snprintf(descriptor, capacity, "{\"label\":%s,\"records\":[{\"name\":\"Ada\"},{\"name\":\"Grace\"}]}",
             template_json);
    ReyinJob *job = NULL;
    CHECK(reyin_printer_submit_sync(printer, descriptor, NULL, 0, "{\"copies\":1}", &job));
    CHECK(reyin_job_wait_sync(job, &json));
    int ok = strstr(json, "\"state\":\"completed\"") && strstr(json, "\"labelsConfirmed\":2");
    printf("template-print: %s\n", ok ? "2 labels completed" : json);
    CHECK(reyin_string_free(json));

    CHECK(reyin_job_free(job));
    CHECK(reyin_printer_free(printer));
    CHECK(reyin_manager_free(manager));
    free(descriptor);
    free(template_json);
    return ok ? 0 : 1;
}
