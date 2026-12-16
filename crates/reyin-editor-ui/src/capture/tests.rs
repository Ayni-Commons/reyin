use super::*;
use dioxus::prelude::*;

fn on(query: &str) -> Capture {
    parse_capture(query).unwrap_or_else(|| panic!("{query:?} should turn capture mode on"))
}

fn plain() -> Capture {
    Capture {
        demo: None,
        theme: None,
    }
}

// ---- The parser ----------------------------------------------------------------------------------

#[test]
fn every_accepted_pair_is_read() {
    assert_eq!(on("capture=1"), plain());
    assert_eq!(on("capture=1&theme=dark").theme, Some(ThemeChoice::Dark));
    assert_eq!(on("theme=light&capture=1").theme, Some(ThemeChoice::Light));
    for (text, id) in [
        ("shipping", DemoId::Shipping),
        ("price", DemoId::Price),
        ("qr", DemoId::Qr),
    ] {
        assert_eq!(on(&format!("capture=1&demo={text}")).demo, Some(id));
    }
    let all = on("capture=1&demo=qr&theme=dark");
    assert_eq!(
        (all.demo, all.theme),
        (Some(DemoId::Qr), Some(ThemeChoice::Dark))
    );
}

#[test]
fn no_query_or_no_capture_means_normal_start_up() {
    assert_eq!(parse_capture(""), None);
    assert_eq!(parse_capture("theme=dark"), None);
    assert_eq!(
        parse_capture("demo=qr&theme=dark"),
        None,
        "demo and theme need capture"
    );
    assert_eq!(parse_capture("capture"), None, "no `=`");
    assert_eq!(parse_capture("capture="), None);
    assert_eq!(parse_capture("&&&"), None);
}

#[test]
fn only_the_exact_values_are_accepted() {
    for query in [
        "capture=0",
        "capture=true",
        "capture=11",
        "capture=%20",
        "capture=1%20",
        "Capture=1",
        "CAPTURE=1",
        "capture =1",
        "capture=%31%31",
    ] {
        assert_eq!(parse_capture(query), None, "{query}");
    }
    // Unknown or near-miss values and names are ignored; capture mode itself stays on.
    for (query, demo, theme) in [
        ("capture=1&theme=system", None, None),
        ("capture=1&theme=Dark", None, None),
        ("capture=1&theme=", None, None),
        ("capture=1&theme=dark%20", None, None),
        ("capture=1&demo=Qr", None, None),
        ("capture=1&demo=", None, None),
        ("capture=1&demo=../../etc/passwd", None, None),
        ("capture=1&selection=1&other=x", None, None),
        ("capture=1&theme=light", None, Some(ThemeChoice::Light)),
        ("capture=1&Theme=dark", None, None),
    ] {
        let got = on(query);
        assert_eq!((got.demo, got.theme), (demo, theme), "{query}");
    }
}

#[test]
fn a_part_without_an_equals_sign_is_skipped() {
    assert_eq!(on("theme&capture=1&demo").theme, None);
    assert_eq!(
        on("theme&capture=1&theme=dark").theme,
        Some(ThemeChoice::Dark)
    );
}

#[test]
fn the_length_limits_are_measured_before_decoding() {
    let at_limit = format!(
        "capture=1&{}",
        "a".repeat(MAX_QUERY_BYTES - "capture=1&".len())
    );
    assert_eq!(at_limit.len(), MAX_QUERY_BYTES);
    assert_eq!(parse_capture(&at_limit), Some(plain()));
    let over = format!("{at_limit}a");
    assert_eq!(
        parse_capture(&over),
        None,
        "256 bytes is the longest query read"
    );

    // A value of 32 raw bytes is read; one of 33 is an unaccepted first occurrence.
    let value_32 = format!("capture=1&demo=qr&theme=dark&x={}", "a".repeat(32));
    assert_eq!(on(&value_32).demo, Some(DemoId::Qr));
    let long_theme = format!("capture=1&theme={}&theme=dark", "a".repeat(33));
    assert_eq!(
        on(&long_theme).theme,
        None,
        "an over-long first value cancels the repeat"
    );
    // The raw size counts, not the decoded size: `%64ark` is 6 raw bytes and decodes to `dark`.
    assert_eq!(on("capture=1&theme=%64ark").theme, Some(ThemeChoice::Dark));
    let padded = format!("capture=1&theme={}", "%64".repeat(11));
    assert_eq!(padded.len() - "capture=1&theme=".len(), 33);
    assert_eq!(on(&padded).theme, None);
    // A name over 32 bytes is skipped.
    let long_name = format!("{}=1&capture=1", "n".repeat(33));
    assert_eq!(parse_capture(&long_name), Some(plain()));
    let long_capture = format!("capture={}", "1".repeat(33));
    assert_eq!(parse_capture(&long_capture), None);
}

#[test]
fn percent_encoding_is_decoded_and_plus_is_literal() {
    assert_eq!(
        on("%63apture=%31").theme,
        None,
        "an encoded name and value are the same"
    );
    assert_eq!(
        on("capture=1&theme=%6Cight").theme,
        Some(ThemeChoice::Light)
    );
    assert_eq!(on("capture=1&theme=%6clight").theme, None, "`l` twice");
    assert_eq!(
        on("capture=1&theme=l%69ght").theme,
        Some(ThemeChoice::Light)
    );
    assert_eq!(on("capture=1&theme=dark+").theme, None);
    assert_eq!(on("capture=1&the+me=dark").theme, None);
    assert_eq!(parse_capture("capture=+1"), None, "`+` is not a space");
    assert_eq!(parse_capture("capture=1+"), None);
}

#[test]
fn a_pair_that_cannot_be_decoded_is_skipped_and_is_not_an_occurrence() {
    for bad in ["%", "%2", "%zz", "%G1", "%1", "%ff", "%c3%28", "%80"] {
        // Bad escapes and bytes that are not UTF-8: the pair is skipped, so a later valid
        // repeat is the first occurrence that counts.
        assert_eq!(
            on(&format!("capture=1&theme={bad}&theme=dark")).theme,
            Some(ThemeChoice::Dark),
            "{bad}"
        );
        assert_eq!(
            on(&format!("capture=1&{bad}=x")),
            plain(),
            "{bad} as a name"
        );
        assert_eq!(
            parse_capture(&format!("capture={bad}")),
            None,
            "{bad} cannot turn capture on"
        );
    }
    // A skipped repeat of `capture` neither turns it on nor off.
    assert_eq!(parse_capture("capture=1&capture=%zz"), Some(plain()));
    assert_eq!(parse_capture("capture=%zz&capture=1"), Some(plain()));
}

#[test]
fn the_first_occurrence_decides() {
    assert_eq!(on("capture=1&theme=blue&theme=dark").theme, None);
    assert_eq!(
        on("capture=1&theme=dark&theme=light").theme,
        Some(ThemeChoice::Dark)
    );
    assert_eq!(on("capture=1&demo=nope&demo=qr").demo, None);
    assert_eq!(on("capture=1&demo=qr&demo=price").demo, Some(DemoId::Qr));
    assert_eq!(parse_capture("capture=0&capture=1"), None);
    assert_eq!(parse_capture("capture=1&capture=0"), None);
    assert_eq!(parse_capture("capture=1&capture="), None);
    assert_eq!(parse_capture("capture=1&capture=2&capture=1"), None);
    assert_eq!(parse_capture("capture=1&capture=1"), Some(plain()));
    assert_eq!(parse_capture("capture=1&%63apture=1"), Some(plain()));
    assert_eq!(parse_capture("capture=1&%63apture=0"), None);
}

#[test]
fn markup_or_a_path_in_a_value_has_no_effect() {
    for hostile in [
        "<script>alert(1)</script>",
        "%3Cscript%3E",
        "../../../etc/passwd",
        "javascript:alert(1)",
        "https://example.com/",
        "'+onerror=x",
        "%00",
        "\u{0}",
        "{{7*7}}",
    ] {
        for name in ["demo", "theme", "selection", "x"] {
            let got = on(&format!("capture=1&{name}={hostile}"));
            assert_eq!(got, plain(), "{name}={hostile}");
        }
        assert_eq!(parse_capture(&format!("capture={hostile}")), None);
        assert_eq!(
            parse_capture(&format!("{hostile}=1&capture=1")),
            Some(plain())
        );
    }
    // The parser's output has no text in it: only enums.
    let _: (Option<DemoId>, Option<ThemeChoice>) = {
        let c = on("capture=1&demo=qr&theme=dark");
        (c.demo, c.theme)
    };
}

#[test]
fn the_fragment_and_a_leading_question_mark_are_not_part_of_the_query() {
    assert_eq!(
        init("?capture=1&theme=dark").and_then(|c| c.theme),
        Some(ThemeChoice::Dark)
    );
    assert!(active());
    assert_eq!(init("capture=1"), Some(plain()));
    assert_eq!(init("??capture=1"), None, "only one `?` is the separator");
    assert!(!active());
    assert_eq!(init(""), None);
    assert_eq!(current(), None);
    // The fragment never reaches `location.search`; one pasted into the query is just text.
    assert_eq!(
        parse_capture("capture=1#theme=dark"),
        None,
        "`1#theme` is not `1`"
    );
    set_for_test(None);
}

// ---- Storage -------------------------------------------------------------------------------------

#[derive(Default)]
struct Counting {
    calls: Cell<u32>,
    data: RefCell<BTreeMap<String, String>>,
}

impl RawStore for &Counting {
    fn get_item(&self, key: &str) -> Result<Option<String>, Refused> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.data.borrow().get(key).cloned())
    }

    fn set_item(&self, key: &str, value: &str) -> Result<(), Refused> {
        self.calls.set(self.calls.get() + 1);
        self.data.borrow_mut().insert(key.into(), value.into());
        Ok(())
    }

    fn remove_item(&self, key: &str) -> Result<(), Refused> {
        self.calls.set(self.calls.get() + 1);
        self.data.borrow_mut().remove(key);
        Ok(())
    }
}

#[test]
fn a_capture_session_makes_zero_storage_calls() {
    let browser = Counting::default();
    browser
        .data
        .borrow_mut()
        .insert("reyin.theme".into(), "light".into());
    let opened = std::cell::Cell::new(false);
    let store = open_store(true, || {
        opened.set(true);
        Some(&browser)
    })
    .expect("capture mode always has a store, so no failure notice can arise");
    assert!(!opened.get(), "the browser's storage is never asked for");

    // Settings, library, queue and printer keys all behave like storage, in memory.
    assert_eq!(
        store.get_item("reyin.theme"),
        Ok(None),
        "a stored theme is not read"
    );
    for key in [
        "reyin.theme",
        "reyin.dark-style",
        "reyin.welcome-startup",
        "reyin.library",
        "reyin.library.bak",
        "reyin.print-queue",
        "reyin.print-queue.bad",
        "reyin.print-printer-settings.bak",
    ] {
        assert_eq!(store.set_item(key, "x"), Ok(()));
        assert_eq!(store.get_item(key), Ok(Some("x".into())));
    }
    assert_eq!(store.remove_item("reyin.library"), Ok(()));
    assert_eq!(store.get_item("reyin.library"), Ok(None));
    assert_eq!(
        browser.calls.get(),
        0,
        "no call reached the browser's storage"
    );
    assert_eq!(
        browser.data.borrow().get("reyin.theme").map(String::as_str),
        Some("light"),
        "what the browser had is untouched"
    );
}

#[test]
fn the_memory_stand_in_is_empty_at_start_and_shared_by_every_store() {
    let browser = Counting::default();
    let first = open_store(true, || Some(&browser)).expect("store");
    let second = open_store(true, || Some(&browser)).expect("store");
    assert_eq!(first.get_item("k"), Ok(None));
    first.set_item("k", "v").expect("set");
    assert_eq!(second.get_item("k"), Ok(Some("v".into())));
}

#[test]
fn outside_capture_mode_the_browser_storage_is_used_and_may_be_missing() {
    let browser = Counting::default();
    let store = open_store(false, || Some(&browser)).expect("store");
    store.set_item("a", "b").expect("set");
    assert_eq!(store.get_item("a"), Ok(Some("b".into())));
    assert_eq!(browser.calls.get(), 2);
    assert!(
        open_store::<&Counting>(false, || None).is_none(),
        "a missing browser storage is still an error outside capture mode"
    );
}

#[test]
fn the_web_storage_choke_point_is_the_only_door_to_the_browser() {
    // `storage::local_storage()` is the one function that asks the window for storage, and it
    // asks only through `open_store`; nothing else in the crate names the browser's Storage.
    let storage = include_str!("../storage.rs");
    assert_eq!(storage.matches(".local_storage()").count(), 1);
    assert!(storage.contains("crate::capture::open_store(crate::capture::active()"));
    for (name, text) in [
        ("lib.rs", include_str!("../lib.rs")),
        ("web_print.rs", include_str!("../web_print.rs")),
        ("web_usb.rs", include_str!("../web_usb.rs")),
        ("print/web_queue.rs", include_str!("../print/web_queue.rs")),
        ("print/prefs.rs", include_str!("../print/prefs.rs")),
        ("welcome.rs", include_str!("../welcome.rs")),
        ("ui/tokens.rs", include_str!("../ui/tokens.rs")),
        ("panel_dock.js", include_str!("../panel_dock.js")),
        ("ui/dialog_drag.js", include_str!("../ui/dialog_drag.js")),
    ] {
        for needle in [
            "local_storage()",
            "localStorage",
            "sessionStorage",
            "indexedDB",
        ] {
            let hits = text
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .filter(|line| line.contains(needle))
                .count();
            assert_eq!(hits, 0, "{name} reaches `{needle}` without the choke point");
        }
    }
}

// ---- The print queue ----------------------------------------------------------------------------

#[test]
fn a_capture_page_launches_without_asking_for_the_queue_lock() {
    let queue = include_str!("../print/web_queue.rs");
    let start = queue
        .find("pub(crate) fn launch_without_queue_lock()")
        .expect("the capture launcher exists");
    let body = &queue[start..];
    let body = &body[..body.find("\n}\n").expect("end of the function")];
    assert!(body.contains("QUEUE_LOCK_HELD.set(true)"));
    for forbidden in ["locks", "request", "BroadcastChannel", "navigator"] {
        assert!(
            !body.contains(forbidden),
            "capture launcher mentions {forbidden}"
        );
    }
    let lib = include_str!("../lib.rs");
    let launch = lib
        .find("pub fn launch_web()")
        .expect("the web entry exists");
    let launch = &lib[launch..];
    let launch = &launch[..launch.find("\n}\n").expect("end")];
    let read = launch.find("capture::init(").expect("the address is read");
    let capture_branch = launch
        .find("launch_without_queue_lock()")
        .expect("capture branch");
    let normal_branch = launch
        .find("launch_with_queue_lock()")
        .expect("normal branch");
    assert!(read < capture_branch && capture_branch < normal_branch);
    // Nothing in the editor reads the address except the web entry.
    let readers = [
        "location().search()",
        "location().href()",
        "location().hash()",
    ];
    let all = [
        include_str!("../lib.rs"),
        include_str!("../web_print.rs"),
        include_str!("../welcome.rs"),
    ];
    let hits: usize = all
        .iter()
        .flat_map(|t| readers.iter().map(move |r| t.matches(r).count()))
        .sum();
    assert_eq!(hits, 1, "only launch_web reads the address");
}

// ---- The demo marker ----------------------------------------------------------------------------

#[test]
fn the_marker_is_absent_only_on_the_three_loopback_hosts() {
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        assert!(!marker_shown(host), "{host}");
    }
    for host in [
        "",
        "example.com",
        "reyin.app",
        "127.0.0.2",
        "127.1",
        "0.0.0.0",
        "a.localhost",
        "localhost.example.com",
        "LOCALHOST",
        "::1",
        "[::2]",
        "localhost:8080",
        "127.0.0.1.example.com",
    ] {
        assert!(marker_shown(host), "{host:?}");
    }
    assert_eq!(MARKER_TEXT, "Demo \u{2013} changes are not saved");
}

#[test]
fn the_marker_component_draws_only_in_capture_mode_and_never_has_user_text() {
    fn app() -> Element {
        rsx! { DemoMarker {} }
    }
    let render = || {
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    };
    set_for_test(None);
    assert!(!render().contains("demo-marker"));
    set_for_test(Some(plain()));
    // The host build has no page, so no host is known: the marker is shown.
    let html = render();
    assert!(html.contains("data-testid=\"demo-marker\""), "{html}");
    assert!(html.contains(MARKER_TEXT));
    set_for_test(None);
}

// ---- Ready and idle ----------------------------------------------------------------------------

fn frame() {
    glue::run_frames();
}

/// Let every queued animation frame (and the frames they queue) run.
fn settle() {
    for _ in 0..8 {
        frame();
    }
}

fn snap() -> Snapshot {
    signals_for_test().snapshot()
}

fn pending_count() -> u32 {
    signals_for_test().pending()
}

fn fresh() {
    reset_signals_for_test();
    settle();
    set_for_test(Some(plain()));
}

/// A page that is ready and idle at epoch 0.
fn ready_and_idle() {
    fresh();
    shell_committed();
    frame();
    assert_eq!(
        snap(),
        Snapshot {
            ready: true,
            idle: true,
            epoch: 0
        }
    );
}

#[test]
fn ready_appears_once_and_idle_never_before_it() {
    fresh();
    assert_eq!(
        snap(),
        Snapshot {
            ready: false,
            idle: false,
            epoch: 0
        }
    );
    // Work and events before ready never produce idle, whatever the frames do.
    drop(pending_through_frame());
    event();
    settle();
    assert!(!snap().ready && !snap().idle);
    shell_committed();
    assert_eq!(
        snap(),
        Snapshot {
            ready: true,
            idle: false,
            epoch: 0
        },
        "ready at epoch 0"
    );
    frame();
    assert_eq!(
        snap(),
        Snapshot {
            ready: true,
            idle: true,
            epoch: 0
        },
        "idle one frame later"
    );
    // Ready is set once: a second commit changes nothing.
    shell_committed();
    frame();
    assert_eq!(
        snap(),
        Snapshot {
            ready: true,
            idle: true,
            epoch: 0
        }
    );
    set_for_test(None);
}

#[test]
fn idle_goes_on_work_and_returns_after_the_counter_reaches_zero() {
    ready_and_idle();
    let load = pending_through_frame();
    assert_eq!(
        snap(),
        Snapshot {
            ready: true,
            idle: false,
            epoch: 1
        },
        "removed at once"
    );
    assert_eq!(pending_count(), 1);
    settle();
    assert!(!snap().idle, "not while work is pending");
    let nested = pending_through_frame();
    assert_eq!(pending_count(), 2);
    drop(load);
    frame();
    assert_eq!(pending_count(), 1);
    frame();
    assert!(!snap().idle, "one piece of work is still pending");
    drop(nested);
    assert_eq!(pending_count(), 1, "the work counts until its frame");
    frame();
    assert_eq!(pending_count(), 0);
    assert!(
        !snap().idle,
        "idle comes one frame after the counter reaches zero"
    );
    frame();
    assert_eq!(
        snap(),
        Snapshot {
            ready: true,
            idle: true,
            epoch: 1
        }
    );
    set_for_test(None);
}

#[test]
fn the_epoch_rises_each_time_idle_is_removed_and_only_then() {
    ready_and_idle();
    for round in 1..=3u32 {
        // An event removes idle (epoch up); with nothing else pending it comes back.
        event();
        assert_eq!(snap().epoch, round);
        assert!(!snap().idle);
        // A second event before that removes nothing more.
        event();
        assert_eq!(snap().epoch, round, "idle was already absent");
        settle();
        assert!(
            snap().idle,
            "back once the events and their frames are over"
        );
        assert_eq!(snap().epoch, round);
    }
    // Work that starts later than one frame after an event raises the epoch if idle was back.
    let late = pending_through_frame();
    assert_eq!(snap().epoch, 4);
    drop(late);
    settle();
    assert!(snap().idle);
    set_for_test(None);
}

#[test]
fn work_that_starts_a_frame_after_an_event_keeps_idle_off_until_it_ends() {
    // The framework renders in its own frame, after the event: counted work that begins after
    // one animation frame must still find idle absent and hold it off until it ends.
    ready_and_idle();
    event();
    assert_eq!(snap().epoch, 1);
    frame();
    assert!(!snap().idle);
    let render = pending_through_frame();
    assert_eq!(snap().epoch, 1, "idle was already off, so the epoch stays");
    frame();
    // The event's own hold is over now, but the work it started is not.
    assert!(!snap().idle, "the work is still pending");
    settle();
    assert!(
        !snap().idle,
        "no frame can bring idle back while the work is held"
    );
    assert_eq!(pending_count(), 1);
    drop(render);
    frame();
    assert!(!snap().idle, "not on the frame that ends the work");
    frame();
    assert!(snap().idle, "one frame after the counter reached zero");
    assert_eq!(snap().epoch, 1);
    set_for_test(None);
}

#[test]
fn an_event_counts_as_pending_work_for_two_frames() {
    ready_and_idle();
    event();
    assert_eq!(pending_count(), 1);
    frame();
    assert_eq!(pending_count(), 1, "still held after one frame");
    frame();
    assert_eq!(pending_count(), 0, "released on the second frame");
    assert!(!snap().idle);
    frame();
    assert!(snap().idle);
    set_for_test(None);
}

#[test]
fn an_increment_or_event_after_a_scheduled_check_cancels_it() {
    ready_and_idle();
    drop(pending_through_frame());
    frame();
    // The frame ended the work and scheduled the idle check; an event now invalidates it.
    assert_eq!(pending_count(), 0);
    event();
    frame();
    assert!(!snap().idle, "the stale check did nothing");
    settle();
    assert!(snap().idle, "the later check, with nothing since, wins");
    set_for_test(None);
}

#[test]
fn a_stray_end_is_ignored_and_nothing_is_counted_outside_capture_mode() {
    fresh();
    assert_eq!(with_signals(Signals::end), None);
    assert_eq!(pending_count(), 0);
    set_for_test(None);
    drop(pending_through_frame());
    settle();
    assert_eq!(pending_count(), 0, "no capture mode, no counting");
    shell_committed();
    settle();
    assert_eq!(
        snap(),
        Snapshot {
            ready: false,
            idle: false,
            epoch: 0
        }
    );
}

#[test]
fn the_page_listens_to_exactly_the_events_of_the_contract() {
    let source = include_str!("../capture.rs");
    assert!(source.contains(r#"["pointerdown", "keydown", "input", "change", "resize"]"#));
    assert!(source.contains("Closure::<dyn FnMut()>::new(super::event)"));
}

#[test]
fn a_frame_that_cannot_be_scheduled_ends_the_count_at_once() {
    // Source-level: the browser glue runs the callback itself when there is no window or the
    // browser refuses the frame, so a pending count cannot stay up for good.
    let source = include_str!("../capture.rs");
    let start = source
        .find("pub(super) fn next_frame(run: impl FnOnce() + 'static) {")
        .expect("wasm glue");
    let body = &source[start..];
    let body = &body[..body.find("\n    }\n").expect("end")];
    assert!(body.contains("window.is_some_and") || body.contains("is_some_and(|window|"));
    assert!(body.contains("request_animation_frame"));
    assert!(body.contains("if !scheduled"), "{body}");
}

// ---- Sending -------------------------------------------------------------------------------------

#[test]
fn a_capture_page_may_send_only_to_a_server_on_this_computer() {
    for allowed in [
        "http://localhost:8632/print",
        "http://127.0.0.1:8632/print",
        "http://[::1]:8632/print",
        "https://localhost/print",
        "http://LOCALHOST:8632/print",
        // The URL parser canonicalises these to the loopback address the request really reaches.
        "http://127.1:8632/print",
    ] {
        assert!(server_allowed(allowed), "{allowed}");
    }
    for refused in [
        "",
        "not a url",
        "file:///etc/passwd",
        "http://example.com/print",
        "http://127.0.0.2:8632/print",
        "http://127.0.0.1.example.com/print",
        "http://localhost.example.com/print",
        "http://a.localhost:8632/print",
        "http://localhost.:8632/print",
        "http://0.0.0.0:8632/print",
        "http://192.168.1.5:8632/print",
        "http://[::2]:8632/print",
        "http://[::ffff:127.0.0.1]:8632/print",
        "http://127.0.0.1@evil.example/print",
        "http://evil.example#@127.0.0.1/print",
        "http://evil.example/@localhost/print",
    ] {
        assert!(!server_allowed(refused), "{refused:?}");
    }
}

#[test]
fn the_send_checks_refuse_in_capture_mode_and_pass_otherwise() {
    set_for_test(None);
    assert_eq!(check_usb(), Ok(()));
    assert_eq!(check_server("http://example.com/print"), Ok(()));
    set_for_test(Some(plain()));
    assert_eq!(check_usb(), Err(USB_REFUSED.to_string()));
    assert_eq!(
        check_server("http://example.com/print"),
        Err(SERVER_REFUSED.to_string())
    );
    assert_eq!(check_server("http://127.0.0.1:8632/print"), Ok(()));
    set_for_test(None);
}

#[test]
fn an_address_typed_into_the_server_box_is_checked_where_it_will_be_sent() {
    // `print_endpoint` is what turns the typed address into the URL that is posted.
    set_for_test(Some(plain()));
    for (typed, ok) in [
        ("localhost:8632", true),
        ("127.0.0.1:8632", true),
        ("http://[::1]:8632", true),
        ("http://localhost:8632/print", true),
        // A phone keyboard's capital letters are lowered before the loopback rule is applied.
        ("Http://127.0.0.1:8632", true),
        ("HTTP://LOCALHOST:8632", true),
        ("Http://EXAMPLE.com:8632", false),
        ("example.com:8632", false),
        ("http://192.168.1.5:8632", false),
        ("https://reyin.example/print", false),
    ] {
        let endpoint = crate::web_print::print_endpoint(typed).expect("a valid address");
        assert_eq!(check_server(&endpoint).is_ok(), ok, "{typed}");
    }
    set_for_test(None);
}

#[test]
fn every_send_path_goes_through_the_checks() {
    use crate::print::options::Adjust;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let send = |target: &str| {
        runtime.block_on(crate::print::send::send(
            target.to_string(),
            std::sync::Arc::from(Vec::new()),
            50_000,
            30_000,
            Adjust::default(),
            None,
        ))
    };
    set_for_test(Some(plain()));
    let usb = send("usb|generic-tspl-203-usb-0416-5011").expect_err("USB is refused");
    assert_eq!(usb, USB_REFUSED);
    let other = send("http://example.com:8632").expect_err("another server is refused");
    assert_eq!(other, SERVER_REFUSED);
    // A server on this computer gets past the check (the host build then has no browser; the
    // phone app would really connect, so its checks are in `mobile_net`).
    #[cfg(not(kind_mobile))]
    let local = send("http://127.0.0.1:8632").expect_err("no browser on the host");
    #[cfg(not(kind_mobile))]
    assert_eq!(local, "web printing needs the browser build");
    // Outside capture mode the same targets are not refused by this check.
    set_for_test(None);
    #[cfg(not(kind_mobile))]
    assert_ne!(
        send("http://example.com:8632").expect_err("no browser"),
        SERVER_REFUSED
    );
    assert_ne!(
        send("usb|generic-tspl-203-usb-0416-5011").expect_err("no device"),
        USB_REFUSED
    );
    // The queue's USB lookup is refused before it asks the browser for a device.
    set_for_test(Some(plain()));
    let queued = runtime.block_on(crate::web_print::queued_usb_for(
        "usb|generic-tspl-203-usb-0416-5011",
    ));
    assert!(matches!(queued, Err(why) if why == USB_REFUSED));
    // The print server's printer list is asked of a server on this computer only.
    let list = |typed: &str| {
        let endpoint = crate::print::server_printer::printers_endpoint(typed).expect("an address");
        runtime.block_on(crate::web_print::get_printers(
            &endpoint,
            &crate::web_print::Cancel::new(),
        ))
    };
    assert_eq!(
        list("http://example.com:8632").expect_err("another server is refused"),
        SERVER_REFUSED
    );
    assert_eq!(
        list("192.168.1.5:8632").expect_err("a network address is refused"),
        SERVER_REFUSED
    );
    #[cfg(not(kind_mobile))]
    {
        assert_eq!(
            list("127.0.0.1:8632").expect_err("no browser on the host"),
            "web printing needs the browser build"
        );
        assert_eq!(
            list("localhost:8632").expect_err("no browser on the host"),
            "web printing needs the browser build"
        );
    }
    set_for_test(None);
    #[cfg(not(kind_mobile))]
    assert_ne!(
        list("http://example.com:8632").expect_err("no browser"),
        SERVER_REFUSED
    );
    set_for_test(Some(plain()));
    // No other path posts a label, asks a server or writes to a USB device without the check.
    let web_print = include_str!("../web_print.rs");
    assert_eq!(
        web_print.matches("check_server(endpoint)?").count(),
        6,
        "the browser, phone and host forms of `post_png` and of `get_printers`"
    );
    // Neither request follows a redirect: the label and the list go only where it was typed.
    assert_eq!(
        web_print
            .matches("set_redirect(web_sys::RequestRedirect::Error)")
            .count(),
        1,
        "`request_init`, which `post_png` and `get_printers` both use"
    );
    assert_eq!(
        web_print.matches("RequestInit::new()").count(),
        1,
        "no other request is built here"
    );
    assert_eq!(
        web_print.matches("check_usb()?").count(),
        2,
        "`print_usb` and `queued_usb_for`"
    );
    set_for_test(None);
}

// ---- Test names ---------------------------------------------------------------------------------

/// Every `data-testid` in the editor's sources, in file order.
fn test_ids() -> Vec<(String, String)> {
    const FILES: [(&str, &str); 11] = [
        ("lib.rs", include_str!("../lib.rs")),
        ("shell.rs", include_str!("../shell.rs")),
        ("ui/card.rs", include_str!("../ui/card.rs")),
        ("panel_dock.rs", include_str!("../panel_dock.rs")),
        ("canvas.rs", include_str!("../canvas.rs")),
        ("library/browser.rs", include_str!("../library/browser.rs")),
        ("library_panel.rs", include_str!("../library_panel.rs")),
        ("print_tab.rs", include_str!("../print_tab.rs")),
        (
            "print/queue_drawer.rs",
            include_str!("../print/queue_drawer.rs"),
        ),
        ("print/discovery.rs", include_str!("../print/discovery.rs")),
        ("capture.rs", include_str!("../capture.rs")),
    ];
    let mut found = Vec::new();
    for (file, text) in FILES {
        let mut rest = text;
        while let Some(at) = rest.find("\"data-testid\":") {
            let after = rest[at + "\"data-testid\":".len()..].trim_start();
            let end = after.find([',', '\n']).unwrap_or(after.len());
            found.push((file.to_string(), after[..end].trim().to_string()));
            rest = &rest[at + 1..];
        }
    }
    found
}

#[test]
fn the_test_names_are_the_fixed_strings_of_the_contract() {
    let found = test_ids();
    for (file, id) in [
        ("lib.rs", "\"screen-design\""),
        ("lib.rs", "\"screen-print\""),
        ("canvas.rs", "\"canvas\""),
        ("library/browser.rs", "\"template-gallery\""),
        ("library/browser.rs", "\"template-search\""),
        ("library_panel.rs", "\"library-search\""),
        ("print_tab.rs", "\"print-send\""),
        ("print_tab.rs", "\"print-printer\""),
        ("print/queue_drawer.rs", "\"print-queue\""),
        ("print/discovery.rs", "\"print-server-toggle\""),
        ("print/discovery.rs", "\"print-server\""),
        ("capture.rs", "\"demo-marker\""),
    ] {
        assert!(
            found.iter().any(|(f, v)| f == file && v == id),
            "{file} lacks {id}"
        );
    }
    // Everything else is a fixed name from a function that returns string literals: no
    // formatting, no user data, no element ids, no file names.
    let computed: Vec<_> = found
        .iter()
        .filter(|(_, v)| !v.starts_with('"'))
        .map(|(f, v)| (f.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        computed,
        [
            (
                "shell.rs",
                "if drawer { None } else { Some(location.testid()) }"
            ),
            ("ui/card.rs", "testid"),
        ]
    );
    assert_eq!(found.len(), 14, "{found:?}");
    for (_, id) in found.iter().filter(|(_, v)| v.starts_with('"')) {
        assert!(!id.contains('{') && !id.contains("format"), "{id}");
    }
    // The dock and panel names are literals, one per key, and agree with the keys and ids.
    use crate::panel_dock::{Location, Panel};
    for (location, name) in [
        (Location::Left, "dock-left"),
        (Location::Right, "dock-right"),
        (Location::BottomLeft, "dock-bottom-left"),
        (Location::BottomRight, "dock-bottom-right"),
        (Location::Floating, "dock-floating"),
    ] {
        assert_eq!(location.testid(), name);
        assert_eq!(location.testid(), format!("dock-{}", location.key()));
    }
    for panel in Panel::ALL {
        assert_eq!(panel.testid(), format!("panel-{}", panel.id()));
    }
}

// ---- The page script and the desktop build ---------------------------------------------------------

#[test]
fn the_pre_paint_script_checks_capture_before_it_reads_anything_stored() {
    let page = include_str!("../../index.html");
    let check = page
        .find("captureTheme(window.location.search)")
        .expect("the script reads the address");
    let first_read = page
        .find("localStorage.getItem")
        .expect("the normal path reads");
    assert!(check < first_read, "capture is checked first");
    assert!(page.contains("query.length > 256"));
    assert_eq!(
        page.matches("length > 32").count(),
        2,
        "name and value limits"
    );
    assert!(
        page.contains("return;"),
        "capture returns before the stored reads"
    );
    assert!(!page.contains("replace(/\\+/"), "`+` stays a literal plus");
    // The same limits as the parser.
    assert_eq!((MAX_QUERY_BYTES, MAX_FIELD_BYTES), (256, 32));
}

#[test]
fn the_parser_is_compiled_for_the_web_target_only() {
    let lib = include_str!("../lib.rs");
    assert!(lib.contains("#[cfg(not(feature = \"desktop\"))]\nmod capture;"));
    assert_eq!(lib.matches("mod capture;").count(), 1);
}

// ---- The page script against the parser -------------------------------------------------------------

/// One row of `queries.json`: a query string and what both parsers must make of it. `expect` is
/// `null` for capture mode off, `""` for on with no theme, `"light"` or `"dark"`.
fn table() -> Vec<(String, Option<&'static str>)> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("queries.json")).expect("the table is JSON");
    rows.iter()
        .map(|row| {
            let query = row["query"].as_str().expect("query").to_string();
            let expect = match row["expect"].as_str() {
                None => None,
                Some("") => Some(""),
                Some("light") => Some("light"),
                Some("dark") => Some("dark"),
                Some(other) => panic!("unknown expectation {other}"),
            };
            (query, expect)
        })
        .collect()
}

#[test]
fn the_rust_parser_agrees_with_the_shared_table() {
    let rows = table();
    assert!(rows.len() >= 60, "{} rows", rows.len());
    for (query, expect) in &rows {
        let want = expect.map(|theme| Capture {
            demo: None,
            theme: match theme {
                "light" => Some(ThemeChoice::Light),
                "dark" => Some(ThemeChoice::Dark),
                _ => None,
            },
        });
        let got = parse_capture(query).map(|c| Capture { demo: None, ..c });
        assert_eq!(got, want, "{query:?}");
        // The page entry hands over `location.search`, which has one `?` in front.
        let from_page = init(&format!("?{query}")).map(|c| Capture { demo: None, ..c });
        assert_eq!(from_page, want, "?{query}");
    }
    set_for_test(None);
}

#[test]
fn the_page_script_agrees_with_the_parser_on_the_shared_table() {
    // The pre-paint script in index.html is a JavaScript port of the parser. Node evaluates it
    // against the same table the Rust parser just passed. Without node the check is skipped:
    // a Rust test cannot run JavaScript itself, so the Rust side above is then the only check.
    let node = std::process::Command::new("node").arg("--version").output();
    if !node.as_ref().is_ok_and(|out| out.status.success()) {
        eprintln!("node is not installed: the page script is not checked against the table");
        return;
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = std::process::Command::new("node")
        .arg(root.join("src/capture/prepaint_check.js"))
        .arg(root.join("index.html"))
        .arg(root.join("src/capture/queries.json"))
        .output()
        .expect("node runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
