#include "reyin.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <deque>
#include <fstream>
#include <iterator>
#include <mutex>
#include <stdexcept>
#include <string>
#include <vector>

static void require(bool condition, const char *step) {
  if (!condition) throw std::runtime_error(step);
}
static std::string quote(const std::string &text) {
  std::string out = "\"";
  static const char hex[] = "0123456789abcdef";
  for (unsigned char ch : text) {
    if (ch == '"' || ch == '\\') { out += '\\'; out += static_cast<char>(ch); }
    else if (ch < 32) { out += "\\u00"; out += hex[ch >> 4]; out += hex[ch & 15]; }
    else out += static_cast<char>(ch);
  }
  return out + '"';
}
// These fixture IDs contain no JSON escapes. This deliberately small extractor
// is only a test helper for known simulator responses, not a public JSON parser.
static std::string field(const std::string &json, const std::string &name) {
  const std::string key = "\"" + name + "\":\"";
  const std::size_t start = json.find(key);
  require(start != std::string::npos, "missing fixture field");
  const std::size_t first = start + key.size(), end = json.find('"', first);
  require(end != std::string::npos && json.substr(first, end - first).find('\\') == std::string::npos,
          "unexpected escaped fixture field");
  return json.substr(first, end - first);
}
struct Result { int32_t status, reentry; std::string json; };
struct State {
  ReyinManager *manager = nullptr;
  std::mutex mutex;
  std::condition_variable changed;
  std::deque<Result> results;
  bool failed = false;
  bool blocked = false;
  void block() { std::lock_guard<std::mutex> lock(mutex); blocked = true; }
  void unblock() { { std::lock_guard<std::mutex> lock(mutex); blocked = false; } changed.notify_all(); }
  std::size_t deliveries = 0;
  std::atomic<unsigned> active{0};
  Result wait() {
    std::unique_lock<std::mutex> lock(mutex);
    require(changed.wait_for(lock, std::chrono::seconds(10), [this] { return failed || !results.empty(); }),
            "callback timed out");
    require(!failed, "foreign callback failed");
    Result result = std::move(results.front()); results.pop_front();
    return result;
  }
};
static void record(void *user, int32_t status, const char *json) noexcept {
  State &state = *static_cast<State *>(user);
  struct Active {
    std::atomic<unsigned> &count;
    explicit Active(std::atomic<unsigned> &value) : count(value) { count.fetch_add(1); }
    ~Active() { count.fetch_sub(1); }
  } active(state.active);
  try {
    const int32_t reentry = reyin_manager_free(state.manager);
    // Copy AFTER reentry changes callback-thread last-error storage.
    Result result{status, reentry, std::string(json)};
    { std::unique_lock<std::mutex> lock(state.mutex);
      state.results.push_back(std::move(result)); ++state.deliveries;
      state.changed.notify_all();
      if (!state.changed.wait_for(lock, std::chrono::seconds(10), [&state] { return !state.blocked; })) {
        state.failed = true; state.changed.notify_all();
      }
    }
  } catch (...) {
    // C++ exceptions never cross the C ABI, even on a failed test path.
    { std::lock_guard<std::mutex> lock(state.mutex); state.failed = true; }
    state.changed.notify_all();
  }
}
struct ManagerOwner {
  State &state;
  ReyinManager *token = nullptr;
  explicit ManagerOwner(State &value) : state(value) {}
  ~ManagerOwner() { state.unblock(); if (token) (void)reyin_manager_free(token); }
  void close() { state.unblock(); require(reyin_manager_free(token) == 0, "external manager free"); token = nullptr; }
};
struct JsonOwner {
  char *pointer = nullptr;
  ~JsonOwner() { if (pointer) (void)reyin_string_free(pointer); }
  std::string take() {
    require(pointer != nullptr, "missing owned JSON");
    std::string text(pointer);
    require(reyin_string_free(pointer) == 0, "owned JSON free"); pointer = nullptr;
    return text;
  }
};
static void successful(const Result &result) {
  require(result.status == 0 && result.reentry == 9, "callback status or reentry");
}
int main(int argc, char **argv) {
  try {
    require(argc == 3, "usage: callback DATA_DIR PNG_FIXTURE");
    // State precedes ManagerOwner, so cleanup joins callbacks before userdata
    // destruction on success, assertion exceptions and receive timeouts alike.
    State state;
    ManagerOwner manager(state);
    const std::string config = "{\"mode\":\"simulator\",\"data_dir\":" + quote(argv[1]) + "}";
    require(reyin_manager_new_n(config.data(), config.size(), &manager.token) == 0, "manager creation");
    state.manager = manager.token;
    require(reyin_manager_discover(manager.token, 100, nullptr, &state) == 14, "null callback admission");
    state.block();
    require(reyin_manager_discover(manager.token, 100, record, &state) == 0, "first discovery admission");
    require(reyin_manager_discover(manager.token, 100, record, &state) == 0, "second discovery admission");
    const Result printers = state.wait(); successful(printers);
    successful(state.wait());
    // Both ordinary workers now wait in native callbacks. Submission cannot
    // execute until all caller-owned input buffers below have been overwritten.
    const std::string printer_id = field(printers.json, "id");
    ReyinPrinter *printer = nullptr;
    require(reyin_manager_printer_n(manager.token, printer_id.data(), printer_id.size(), &printer) == 0,
            "printer lookup");
    std::ifstream file(argv[2], std::ios::binary);
    require(file.good(), "fixture open");
    std::vector<uint8_t> data((std::istreambuf_iterator<char>(file)), std::istreambuf_iterator<char>());
    require(!data.empty(), "empty fixture");
    std::string descriptor = "{\"format\":\"png\"}";
    std::string options = "{\"copies\":3,\"mediaSize\":{\"width\":20000,\"length\":10000}}";
    std::string metadata = "{\"title\":\"native callback fixture\",\"hold\":true,\"containsSecrets\":true}";
    require(reyin_printer_submit_with_n(printer, descriptor.data(), descriptor.size(), data.data(), data.size(),
            options.data(), options.size(), metadata.data(), metadata.size(), record, &state) == 0,
            "submission admission");
    std::fill(data.begin(), data.end(), 0); std::vector<uint8_t>().swap(data);
    descriptor.assign(descriptor.size(), 'x'); options.assign(options.size(), 'x');
    metadata.assign(metadata.size(), 'x');
    state.unblock();
    const Result submitted = state.wait(); successful(submitted);
    const std::string job_id = field(submitted.json, "jobId");
    ReyinJob *job = nullptr;
    require(reyin_manager_job_n(manager.token, job_id.data(), job_id.size(), &job) == 0, "job lookup");
    JsonOwner json;
    require(reyin_job_info_json(job, &json.pointer) == 0, "held snapshot");
    const std::string held = json.take();
    require(field(held, "state") == "held" && field(held, "title") == "native callback fixture", "metadata ownership");
    require(reyin_job_release(job, record, &state) == 0, "release admission");
    successful(state.wait());
    require(reyin_job_wait(job, record, &state) == 0, "wait admission");
    const Result done = state.wait(); successful(done);
    require(field(done.json, "state") == "completed" && done.json.find("\"labelsConfirmed\":3") != std::string::npos,
            "three labels confirmed");
    manager.close();
    require(state.active.load() == 0, "callback still active after free");
    require(state.deliveries == 5 && state.results.empty() && !state.failed, "completion count");
    require(reyin_job_free(job) == 14 && reyin_printer_free(printer) == 14, "stale handles");
    std::puts("native C++ callbacks: copied inputs, 3 labels, exact-once and quiescent free");
    return 0;
  } catch (const std::exception &error) {
    std::fprintf(stderr, "callback test: %s\n", error.what()); return 1;
  }
}
