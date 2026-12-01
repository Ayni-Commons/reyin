//! End-to-end tests through the `TransportProvider` interface, as `reyin-core` uses it.

use std::time::Duration;

use reyin_model::transport::{
    DeviceAddress, DeviceEvent, LinkState, Transport, TransportError, TransportKind,
    TransportProvider,
};
use reyin_sim::{Emulator, Fault, SimDevice, SimEvent, SimProvider};

async fn next(
    events: &mut futures_core::stream::BoxStream<'static, DeviceEvent>,
) -> Option<DeviceEvent> {
    std::future::poll_fn(|cx| events.as_mut().poll_next(cx)).await
}

fn addr(dev: &SimDevice) -> DeviceAddress {
    DeviceAddress {
        kind: TransportKind::Sim,
        address: dev.address(),
    }
}

async fn setup(faults: Vec<Fault>) -> (SimProvider, SimDevice, Box<dyn Transport>) {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1").with_faults(faults);
    provider.add(dev.clone());
    let link = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open");
    (provider, dev, link)
}

/// A 16 x 2 label: first row black, second row the left half black.
const LABEL: &[u8] = b"^XA^PW16^LL2^FO0,0^GFA,4,4,2,FFFFFF00^FS^XZ";

async fn read_reply(link: &dyn Transport) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        let n = link
            .read(&mut buf, Duration::from_millis(100))
            .await
            .expect("read");
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

#[tokio::test(start_paused = true)]
async fn discovery_lists_plugged_devices_with_zebra_ids() {
    let (provider, dev, _link) = setup(vec![]).await;
    assert_eq!(provider.kind(), TransportKind::Sim);
    let found = provider
        .discover(Duration::from_secs(1))
        .await
        .expect("discover");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].address, addr(&dev));
    assert_eq!(found[0].ids.usb_vid, Some(0x0A5F));
    // Other transport kinds and unknown addresses are refused.
    let other = DeviceAddress {
        kind: TransportKind::Tcp,
        address: dev.address(),
    };
    assert!(matches!(
        provider.open(&other, &Default::default()).await,
        Err(TransportError::Unsupported)
    ));
    let missing = DeviceAddress {
        kind: TransportKind::Sim,
        address: "sim:nope:1".into(),
    };
    assert!(matches!(
        provider.open(&missing, &Default::default()).await,
        Err(TransportError::Gone)
    ));
}

#[tokio::test(start_paused = true)]
async fn printed_raster_is_reconstructed_across_chunked_writes() {
    let (_p, dev, link) = setup(vec![]).await;
    for chunk in LABEL.chunks(5) {
        link.write_all(chunk).await.expect("write");
    }
    let pages = dev.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!(
        (pages[0].width, pages[0].length, pages[0].dpi),
        (16, 2, 203)
    );
    assert_eq!(&*pages[0].raster, &[0xFF, 0xFF, 0xFF, 0x00]);
}

#[tokio::test(start_paused = true)]
async fn host_status_and_identification_replies() {
    let (_p, _dev, link) = setup(vec![]).await;
    link.write_all(b"~HS").await.expect("write");
    let reply = read_reply(link.as_ref()).await;
    assert_eq!(reply.iter().filter(|b| **b == 0x02).count(), 3, "{reply:?}");
    assert_eq!(reply.iter().filter(|b| **b == 0x03).count(), 3, "{reply:?}");
    link.write_all(b"~HI").await.expect("write");
    let reply = read_reply(link.as_ref()).await;
    assert!(reply.starts_with(b"\x02ZD421"), "{reply:?}");
    // No reply pending: a read times out with 0 bytes.
    let mut buf = [0u8; 8];
    assert_eq!(
        link.read(&mut buf, Duration::from_millis(50))
            .await
            .expect("read"),
        0
    );
}

#[tokio::test(start_paused = true)]
async fn paper_out_stops_printing_until_media_is_reloaded() {
    let (_p, dev, link) = setup(vec![Fault::PaperOutAfterLabels(2)]).await;
    link.write_all(b"^XA^PW8^LL1^PQ3^FO0,0^GFA,1,1,1,80^FS^XZ")
        .await
        .expect("write");
    assert_eq!(dev.printed().len(), 2);
    assert!(dev.timeline().contains(&SimEvent::PaperOut));
    // ~HS reports paper out (first field after the communication settings) and one
    // label still waiting.
    link.write_all(b"~HS").await.expect("write");
    let reply = String::from_utf8(read_reply(link.as_ref()).await).expect("ascii");
    let line1: Vec<&str> = reply
        .split("\r\n")
        .next()
        .unwrap_or("")
        .trim_matches(['\x02', '\x03'])
        .split(',')
        .collect();
    assert_eq!(line1.get(1), Some(&"1"), "{reply:?}");
    let hs = dev.host_status();
    assert_eq!((hs.formats_in_buffer, hs.labels_remaining), (1, 1));
    dev.reload_media();
    assert_eq!(dev.printed().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn cancel_all_drops_waiting_formats() {
    let (_p, dev, link) = setup(vec![Fault::PaperOutAfterLabels(1)]).await;
    link.write_all(b"^XA^PW8^LL1^PQ5^FO0,0^GFA,1,1,1,80^FS^XZ")
        .await
        .expect("write");
    link.write_all(b"~JA").await.expect("write");
    dev.reload_media();
    assert_eq!(dev.printed().len(), 1);
    assert!(dev.timeline().contains(&SimEvent::Canceled(1)));
}

#[tokio::test(start_paused = true)]
async fn unplug_mid_job_then_replug_on_a_new_port() {
    let (provider, dev, link) = setup(vec![Fault::UnplugAt {
        after_bytes: 10,
        replug_after: Some(Duration::from_millis(500)),
        new_port: true,
    }])
    .await;
    let mut events = provider.watch();
    let mut state = link.link_state();
    let old = addr(&dev);
    assert!(matches!(
        link.write_all(LABEL).await,
        Err(TransportError::Gone)
    ));
    assert!(dev.printed().is_empty());
    assert!(!dev.is_plugged());
    assert_eq!(*state.borrow_and_update(), LinkState::Down);
    assert_eq!(
        next(&mut events).await,
        Some(DeviceEvent::Removed(old.clone()))
    );
    // Comes back after the delay, at a different address.
    let Some(DeviceEvent::Added(found)) = next(&mut events).await else {
        panic!("no replug event")
    };
    assert_ne!(found.address, old);
    assert!(dev.is_plugged());
    // The old link stays dead; a new one prints. Only the first 10 bytes arrived before
    // the unplug, so the emulator saw an unfinished format and must start clean at ^XA.
    assert!(matches!(
        link.write_all(LABEL).await,
        Err(TransportError::Gone)
    ));
    let link2 = provider
        .open(&found.address, &Default::default())
        .await
        .expect("reopen");
    link2.write_all(LABEL).await.expect("write");
    assert_eq!(dev.printed().len(), 1);
    let t = dev.timeline();
    assert!(t.contains(&SimEvent::Received(10)), "{t:?}");
    assert!(t.contains(&SimEvent::Unplugged));
}

#[tokio::test(start_paused = true)]
async fn unplug_without_replug_waits_for_the_test() {
    let (provider, dev, link) = setup(vec![Fault::UnplugAt {
        after_bytes: 0,
        replug_after: None,
        new_port: false,
    }])
    .await;
    assert!(matches!(
        link.write_all(b"~HS").await,
        Err(TransportError::Gone)
    ));
    let mut buf = [0u8; 4];
    assert!(matches!(
        link.read(&mut buf, Duration::from_millis(10)).await,
        Err(TransportError::Gone)
    ));
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!dev.is_plugged());
    assert!(
        provider
            .discover(Duration::from_secs(1))
            .await
            .expect("discover")
            .is_empty()
    );
    dev.replug(false);
    // Same port: the old link works again.
    link.write_all(LABEL).await.expect("write after replug");
    assert_eq!(dev.printed().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stall_fails_one_write_then_recovers() {
    let (_p, dev, link) = setup(vec![Fault::StallAt { after_bytes: 4 }]).await;
    let err = link.write_all(LABEL).await.expect_err("stall");
    assert!(matches!(err, TransportError::Pipe(_)));
    let e: reyin_model::Error = err.into();
    assert!(e.retryable);
    // Nothing from the stalled write arrived; the retried write goes through whole.
    link.write_all(LABEL).await.expect("retry");
    assert_eq!(dev.printed().len(), 1);
    assert!(dev.timeline().contains(&SimEvent::Stalled));
    assert_eq!(
        dev.timeline()
            .iter()
            .filter(|e| matches!(e, SimEvent::Received(_)))
            .count(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn hostile_input_is_rejected_one_by_one() {
    for bad in [
        &b"^XA^PW99999^LL99999^XZ"[..],
        b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,ZZ^FS^XZ",
        b"^XA^PW8^LL1^FO0,0^GFB,1,1,1,\x00^FS^XZ",
        b"^XA^PW8^LL1^FO0,0^GFA,99999999,99999999,1,00^FS^XZ",
    ] {
        let (_p, dev, link) = setup(vec![]).await;
        link.write_all(bad)
            .await
            .expect("the link accepts any bytes");
        assert!(dev.printed().is_empty(), "{bad:?}");
        let rejected = dev
            .timeline()
            .iter()
            .filter(|e| matches!(e, SimEvent::Rejected(_)))
            .count();
        assert_eq!(rejected, 1, "{bad:?}");
    }
    let (_p, dev, link) = setup(vec![]).await;
    link.write_all(b"\xff\xfe^^^~~~").await.expect("write");
    assert!(dev.printed().is_empty());
}

#[tokio::test(start_paused = true)]
async fn stored_pages_are_bounded() {
    let (_p, dev, link) = setup(vec![]).await;
    // 50 full-size labels from 1.6 KB of input: only 128 MiB of rasters are kept.
    for _ in 0..50 {
        link.write_all(b"^XA^PW8192^LL8192^GFA,1,1,1,00^XZ")
            .await
            .expect("write");
    }
    let pages = dev.printed();
    let kept: usize = pages.iter().map(|p| p.raster.len()).sum();
    assert!(kept <= reyin_sim::MAX_KEPT_RASTER_BYTES, "{kept}");
    assert_eq!(pages.len() as u64 + dev.pages_dropped(), 50);
    assert!(pages.iter().all(|p| p.raster.len() == 1024 * 8192));
    // 99 999 copies from 14 bytes: page count and timeline stay capped, and copies
    // share one raster.
    link.write_all(b"^XA^PQ99999^XZ").await.expect("write");
    assert_eq!(dev.printed().len(), reyin_sim::MAX_KEPT_PAGES);
    assert!(dev.timeline().len() <= reyin_sim::MAX_TIMELINE_EVENTS);
    let pages = dev.printed();
    assert!(std::sync::Arc::ptr_eq(
        &pages[0].raster,
        &pages[pages.len() - 1].raster
    ));
}

#[tokio::test(start_paused = true)]
async fn print_buffer_is_bounded_while_paper_is_out() {
    let (_p, dev, link) = setup(vec![Fault::PaperOutAfterLabels(1)]).await;
    let many = b"^XA^PQ99999^XZ".repeat(reyin_sim::MAX_BUFFERED_FORMATS + 500);
    link.write_all(&many).await.expect("write");
    // The format cap keeps the waiting copies far below u32::MAX; the status query
    // clamps anyway.
    link.write_all(b"~HS").await.expect("write");
    let hs = dev.host_status();
    assert_eq!(
        hs.formats_in_buffer as usize,
        reyin_sim::MAX_BUFFERED_FORMATS
    );
    assert!(hs.labels_remaining > 99_999 * 1000);
    assert!(
        dev.timeline()
            .iter()
            .any(|e| matches!(e, SimEvent::Rejected(r) if r == "print buffer full"))
    );
}

#[tokio::test(start_paused = true)]
async fn earliest_fault_fires_first_and_later_ones_wait() {
    // A stall at byte 4 fires first; the unplug at byte 10 still happens on the retry.
    let (_p, dev, link) = setup(vec![
        Fault::UnplugAt {
            after_bytes: 10,
            replug_after: None,
            new_port: false,
        },
        Fault::StallAt { after_bytes: 4 },
    ])
    .await;
    assert!(matches!(
        link.write_all(LABEL).await,
        Err(TransportError::Pipe(_))
    ));
    assert!(matches!(
        link.write_all(LABEL).await,
        Err(TransportError::Gone)
    ));
    assert!(dev.timeline().contains(&SimEvent::Received(10)));
    // Two unplugs: the earlier one cuts, whatever the list order.
    for faults in [
        vec![
            Fault::UnplugAt {
                after_bytes: 20,
                replug_after: None,
                new_port: false,
            },
            Fault::UnplugAt {
                after_bytes: 10,
                replug_after: None,
                new_port: false,
            },
        ],
        vec![
            Fault::UnplugAt {
                after_bytes: 10,
                replug_after: None,
                new_port: false,
            },
            Fault::UnplugAt {
                after_bytes: 20,
                replug_after: None,
                new_port: false,
            },
        ],
    ] {
        let (_p, dev, link) = setup(faults).await;
        assert!(matches!(
            link.write_all(LABEL).await,
            Err(TransportError::Gone)
        ));
        assert!(
            dev.timeline().contains(&SimEvent::Received(10)),
            "{:?}",
            dev.timeline()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn stale_links_stay_gone_after_a_new_port() {
    let (provider, dev, old) = setup(vec![Fault::UnplugAt {
        after_bytes: 0,
        replug_after: None,
        new_port: true,
    }])
    .await;
    let old_state = old.link_state();
    assert!(old.write_all(b"~HI").await.is_err());
    dev.replug(true);
    let new = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open new");
    new.write_all(b"~HI").await.expect("write");
    let mut buf = [0u8; 64];
    assert!(matches!(
        old.read(&mut buf, Duration::from_millis(10)).await,
        Err(TransportError::Gone)
    ));
    assert_eq!(*old_state.borrow(), LinkState::Down);
    assert_eq!(*old.link_state().borrow(), LinkState::Down);
    assert_eq!(*new.link_state().borrow(), LinkState::Up);
    assert!(read_reply(new.as_ref()).await.starts_with(b"\x02ZD421"));
}

#[tokio::test(start_paused = true)]
async fn many_plug_events_are_all_delivered() {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1");
    assert!(provider.add(dev.clone()));
    // A second device with the same serial would share its addresses: refused.
    assert!(!provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1")));
    let mut events = provider.watch();
    for _ in 0..200 {
        dev.unplug();
        dev.replug(false);
    }
    let mut seen = 0;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(10), next(&mut events)).await
    {
        seen += 1;
    }
    assert_eq!(seen, 400);
}

#[test]
fn works_without_a_tokio_runtime() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    // The simulator never waits on a write, so polling once must finish it.
    fn now<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("pending without a runtime"),
        }
    }
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1").with_faults(vec![
        Fault::UnplugAt {
            after_bytes: 4,
            replug_after: Some(Duration::from_millis(1)),
            new_port: false,
        },
    ]);
    assert!(provider.add(dev.clone()));
    let link = now(provider.open(&addr(&dev), &Default::default())).expect("open");
    // Without a runtime there is no automatic replug, and no panic.
    assert!(matches!(
        now(link.write_all(LABEL)),
        Err(TransportError::Gone)
    ));
    assert!(!dev.is_plugged());
    dev.replug(false);
    now(link.write_all(LABEL)).expect("write after replug");
}

#[tokio::test(start_paused = true)]
async fn waiting_full_size_pages_are_bounded_by_bytes() {
    // 21 bytes each, 8 MiB of page each: without a byte cap, 1000 of them would hold
    // about 8 GiB while paper is out.
    let (_p, dev, link) = setup(vec![Fault::PaperOutAfterLabels(1)]).await;
    let many = b"^XA^PW8192^LL8192^XZ".repeat(1000);
    link.write_all(&many).await.expect("write");
    let page = 1024 * 8192;
    let hs = dev.host_status();
    assert_eq!(
        hs.formats_in_buffer as usize,
        reyin_sim::MAX_BUFFERED_RASTER_BYTES / page
    );
    // Reloading prints them and frees the budget for new formats.
    dev.reload_media();
    assert_eq!(dev.host_status().formats_in_buffer, 0);
    link.write_all(b"^XA^PW8192^LL8192^XZ")
        .await
        .expect("write");
    assert_eq!(dev.host_status().formats_in_buffer, 0);
}

#[tokio::test(start_paused = true)]
async fn stale_automatic_replug_does_nothing() {
    let (_p, dev, link) = setup(vec![Fault::UnplugAt {
        after_bytes: 0,
        replug_after: Some(Duration::from_secs(10)),
        new_port: false,
    }])
    .await;
    assert!(link.write_all(b"~HS").await.is_err());
    dev.replug(false);
    dev.unplug();
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!dev.is_plugged(), "the old timer must not replug");
}

#[tokio::test(start_paused = true)]
async fn deterministic_print_timing_and_custom_buffer_limits() {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "TIMING")
        .with_print_speed(2)
        .with_buffer_limits(1, 4);
    provider.add(dev.clone());
    let link = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open");
    link.write_all(LABEL).await.expect("write");
    assert!(dev.printed().is_empty());
    link.write_all(LABEL).await.expect("write");
    assert_eq!(dev.host_status().formats_in_buffer, 1);
    assert!(dev.timeline().iter().any(
        |event| matches!(event, SimEvent::Rejected(message) if message == "print buffer full")
    ));
    dev.advance_time(Duration::from_millis(499));
    assert!(dev.printed().is_empty());
    dev.advance_time(Duration::from_millis(1));
    assert_eq!(dev.printed().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn cover_and_ribbon_faults_pause_and_resume() {
    let (_p, dev, link) = setup(vec![Fault::CoverOpenAt {
        after_bytes: 5,
        duration: Duration::from_millis(500),
    }])
    .await;
    link.write_all(LABEL).await.expect("write");
    assert!(dev.host_status().head_up);
    assert_eq!(
        dev.host_status().formats_in_buffer,
        1,
        "{:?}",
        dev.timeline()
    );
    assert!(dev.printed().is_empty());
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::task::yield_now().await;
    assert!(!dev.host_status().head_up);
    assert_eq!(dev.printed().len(), 1);

    let (_p, dev, link) = setup(vec![Fault::RibbonOutAfterLabels(1)]).await;
    link.write_all(b"^XA^PW8^LL1^PQ2^FO0,0^GFA,1,1,1,80^FS^XZ")
        .await
        .expect("write");
    assert!(dev.host_status().ribbon_out);
    assert_eq!(dev.printed().len(), 1);
    dev.reload_ribbon();
    assert_eq!(dev.printed().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn power_cycle_drops_unprinted_work_and_recovers() {
    let (_p, dev, link) = setup(vec![Fault::PowerCycleAt {
        after_bytes: 10,
        off_for: Duration::from_millis(100),
    }])
    .await;
    assert!(link.write_all(LABEL).await.is_err());
    assert!(dev.timeline().contains(&SimEvent::PowerCycled));
    assert!(dev.printed().is_empty());
    tokio::time::sleep(Duration::from_millis(100)).await;
    tokio::task::yield_now().await;
    assert!(dev.is_plugged());
    link.write_all(LABEL).await.expect("write");
    assert_eq!(dev.printed().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn slow_link_drop_replies_and_ble_disconnect_are_deterministic() {
    let started = tokio::time::Instant::now();
    let (_p, _dev, link) = setup(vec![Fault::SlowLink { bytes_per_sec: 10 }]).await;
    link.write_all(b"0123456789").await.expect("write");
    assert_eq!(started.elapsed(), Duration::from_secs(1));

    let (_p, dev, link) = setup(vec![Fault::DropReplies { probability: 1.0 }]).await;
    link.write_all(b"~HS").await.expect("write");
    assert!(read_reply(link.as_ref()).await.is_empty());
    assert!(
        dev.timeline()
            .iter()
            .any(|event| matches!(event, SimEvent::ReplyDropped(_)))
    );

    let (_p, dev, link) = setup(vec![Fault::BleDisconnectAt { after_bytes: 2 }]).await;
    assert!(link.write_all(b"~HS").await.is_err());
    assert!(!dev.is_plugged());
    dev.replug(false);
    assert!(dev.is_plugged());
}

#[tokio::test(start_paused = true)]
async fn large_clock_advances_catch_up_every_due_label() {
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "CATCHUP").with_print_speed(4);
    provider.add(dev.clone());
    let link = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open");
    link.write_all(b"^XA^PW8^LL1^PQ5^FO0,0^GFA,1,1,1,80^FS^XZ")
        .await
        .expect("write");
    assert!(dev.printed().is_empty());

    dev.advance_time(Duration::from_secs(10));

    assert_eq!(dev.printed().len(), 5);
    assert_eq!(dev.host_status().formats_in_buffer, 0);
}

/// The P-touch device answers as a P-touch printer (12 mm laminated tape, 16-byte head),
/// prints a `G` raster line, and confirms the page with a completed status.
#[tokio::test(start_paused = true)]
async fn brother_pt_answers_as_a_ptouch_printer_and_prints_g_lines() {
    assert_eq!("brother-pt".parse::<Emulator>(), Ok(Emulator::BrotherPt));
    assert_eq!(Emulator::ALL.len(), 10);
    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::BrotherPt, "brother-pt-p700", "PTOUCH");
    provider.add(dev.clone());
    let link = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open");
    link.write_all(b"\x1BiS").await.expect("status");
    let status = read_reply(link.as_ref()).await;
    assert_eq!(status.len(), 32, "{status:?}");
    assert_eq!((status[10], status[11]), (12, 0x01));
    let mut job = b"\x1B@\x4D\x00\x47\x10\x00".to_vec();
    job.extend_from_slice(&[0x80; 16]);
    job.push(0x1A);
    link.write_all(&job).await.expect("write");
    let _ = read_reply(link.as_ref()).await;
    assert_eq!(dev.printed().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn brother_completion_is_confirmed_only_after_physical_printing() {
    let provider = SimProvider::new();
    let dev =
        SimDevice::new(Emulator::BrotherQl, "brother-ql-820nwb", "BROTHER").with_print_speed(1);
    provider.add(dev.clone());
    let link = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open");
    link.write_all(b"\x1B@\x4D\x00\x67\x00\x01\x80\x1A")
        .await
        .expect("write");
    assert!(read_reply(link.as_ref()).await.is_empty());
    assert!(dev.printed().is_empty());

    link.write_all(b"\x1BiS").await.expect("status");
    let status = read_reply(link.as_ref()).await;
    assert_eq!(status.len(), 32, "{status:?}");
    assert_eq!(status[18], 0);

    dev.advance_time(Duration::from_secs(1));

    assert_eq!(dev.printed().len(), 1);
    let completed = read_reply(link.as_ref()).await;
    assert_eq!(completed.len(), 32, "{completed:?}");
    assert_eq!(completed[18], 1);
}

#[tokio::test(start_paused = true)]
async fn niimbot_page_counter_advances_only_after_physical_printing() {
    fn frame(command: u8, payload: &[u8]) -> Vec<u8> {
        let length = payload.len() as u8;
        let checksum = command ^ length ^ payload.iter().fold(0, |sum, byte| sum ^ byte);
        let mut frame = vec![0x55, 0x55, command, length];
        frame.extend_from_slice(payload);
        frame.extend_from_slice(&[checksum, 0xAA, 0xAA]);
        frame
    }

    let provider = SimProvider::new();
    let dev = SimDevice::new(Emulator::Niimbot, "niimbot-b1", "NIIMBOT").with_print_speed(1);
    provider.add(dev.clone());
    let link = provider
        .open(&addr(&dev), &Default::default())
        .await
        .expect("open");
    let job = [
        frame(0x03, &[]),
        frame(0x13, &[0, 1, 0, 8]),
        frame(0x85, &[0, 0, 0, 0, 0, 1, 0x80]),
        frame(0xE3, &[]),
    ]
    .concat();
    link.write_all(&job).await.expect("write");
    read_reply(link.as_ref()).await;
    assert!(dev.printed().is_empty());

    link.write_all(&frame(0xA3, &[])).await.expect("status");
    assert_eq!(read_reply(link.as_ref()).await, frame(0xA3, &[0, 0]));

    dev.advance_time(Duration::from_secs(1));

    assert_eq!(dev.printed().len(), 1);
    link.write_all(&frame(0xA3, &[])).await.expect("status");
    assert_eq!(read_reply(link.as_ref()).await, frame(0xA3, &[0, 1]));
}
