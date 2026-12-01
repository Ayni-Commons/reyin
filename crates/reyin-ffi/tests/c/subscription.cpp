// Simulator-only native event ABI proof; no system providers.
#include "reyin.h"
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <mutex>
#include <stdexcept>
#include <string>
static void require(bool okay, const char *step) {
  if (!okay) throw std::runtime_error(step);
}
struct State {
  ReyinManager *manager = nullptr;
  uint64_t subscription = 0;
  std::mutex mutex;
  std::condition_variable changed;
  unsigned events = 0;
  bool failed = false;
};
static void event(void *user, int32_t status, const char *json) noexcept {
  State &state = *static_cast<State *>(user);
  bool failed = true;
  try {
    const int32_t freed = reyin_manager_free(state.manager);
    const int32_t unsubscribed = reyin_manager_unsubscribe(state.manager, state.subscription);
    // Copy after reentry mutates TLS: callback JSON owns independent storage.
    const std::string copied(json);
    failed = status != 0 || freed != 9 || unsubscribed != 9 ||
        copied.find("\"type\":\"printer-added\"") == std::string::npos;
  } catch (...) { /* No foreign exception may cross the C ABI. */ }
  { std::lock_guard<std::mutex> lock(state.mutex);
    state.failed = state.failed || failed; ++state.events;
  }
  state.changed.notify_all();
}
struct Owner {
  State &state;
  explicit Owner(State &value) : state(value) {}
  ~Owner() { if (state.manager) (void)reyin_manager_free(state.manager); }
};
struct Json {
  char *value = nullptr;
  ~Json() { if (value) (void)reyin_string_free(value); }
};
static std::string quote(const char *input) {
  std::string out = "\"";
  for (; *input; ++input) {
    require(static_cast<unsigned char>(*input) >= 32, "invalid fixture path");
    if (*input == '"' || *input == '\\') out += '\\';
    out += *input;
  }
  return out + '"';
}
int main(int argc, char **argv) {
  try {
    require(argc == 2, "usage: subscription DATA_DIR");
    State state; // Owner joins before userdata destruction on every exit.
    Owner owner(state);
    const std::string config = "{\"mode\":\"simulator\",\"data_dir\":" + quote(argv[1]) + "}";
    require(reyin_manager_new_n(config.data(),config.size(),&state.manager) == 0, "manager");
    require(reyin_manager_subscribe(state.manager,event,&state,&state.subscription) == 0, "subscribe");
    Json json;
    require(reyin_manager_discover_sync(state.manager,10,&json.value) == 0, "discovery");
    { std::unique_lock<std::mutex> lock(state.mutex);
      require(state.changed.wait_for(lock,std::chrono::seconds(10),[&state] { return state.events != 0; }), "event timeout");
      require(!state.failed && state.events == 1, "event/reentry/JSON");
    }
    require(reyin_manager_unsubscribe(state.manager,state.subscription) == 0, "unsubscribe");
    require(reyin_manager_unsubscribe(state.manager,state.subscription) == 14, "stale subscription");
    for (unsigned i = 0; i < 128; ++i) {
      require(reyin_manager_subscribe(state.manager,event,&state,&state.subscription) == 0, "idle subscribe");
      require(reyin_manager_unsubscribe(state.manager,state.subscription) == 0, "idle unsubscribe");
    }
    require(reyin_manager_free(state.manager) == 0, "free"); state.manager = nullptr;
    { std::lock_guard<std::mutex> lock(state.mutex); require(!state.failed && state.events == 1,"late event"); }
    std::puts("native subscription: one event, reentry busy, 128 idle cycles, quiescent cleanup");
    return 0;
  } catch (const std::exception &error) { std::fprintf(stderr,"%s\n",error.what()); return 1; }
}
