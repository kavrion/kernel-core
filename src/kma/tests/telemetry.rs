// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Host tests for KMA manager instrumentation, events and log formatting.

use alloc::string::String;
use core::fmt::Write as _;

use crate::kma::*;

use super::support::*;

#[test]
fn manager_records_stats_events_and_log_lines() {
    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::new();
    assert_eq!(
        load_with_mock(&mut manager, DEMO_BAD, &mut pages, &mut frames, root),
        Err(KmaManagerError::Load(KmaLoadError::BadSignature))
    );
    assert_eq!(manager.stats().rejected_signatures, 1);
    assert_eq!(manager.stats().failed_loads, 1);
    assert_eq!(manager.stats().loads, 0);
    assert_eq!(manager.stats().active_modules, 0);
    assert_eq!(frames.allocated_count(), 1);
    assert!(
        manager
            .events()
            .events()
            .any(|event| matches!(event, KmaEvent::SignatureRejected))
    );

    load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root).expect("load demo");
    let handle = manager.acquire("kma-demo").expect("acquire");
    let mut exited = None;
    assert_eq!(
        unload_with_mock(
            &mut manager,
            "kma-demo",
            &mut pages,
            &mut frames,
            root,
            &mut exited
        ),
        Err(KmaManagerError::Registry(KmaRegistryError::Busy(1)))
    );
    manager.release(handle).expect("release");
    unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload demo");
    let stats = manager.stats();
    assert_eq!(stats.loads, 1);
    assert_eq!(stats.unloads, 1);
    assert_eq!(stats.rejected_signatures, 1);
    assert_eq!(stats.busy_unloads, 1);
    assert_eq!(stats.failed_loads, 1);
    assert_eq!(stats.active_modules, 0);
    assert_eq!(stats.active_pages, 0);
    assert_eq!(stats.peak_modules, 1);
    assert_eq!(stats.peak_pages, 5);
    assert!(
        manager
            .events()
            .events()
            .any(|event| matches!(event, KmaEvent::Loaded { .. }))
    );
    assert!(
        manager
            .events()
            .events()
            .any(|event| matches!(event, KmaEvent::UnloadBusy { .. }))
    );
    assert!(
        manager
            .events()
            .events()
            .any(|event| matches!(event, KmaEvent::Unloaded { .. }))
    );

    let mut log = String::new();
    manager.write_log(&mut log).expect("format log");
    assert!(log.contains("kma: stats"));
    assert!(log.contains("rejected_signatures=1"));
    assert!(log.contains("kma: signature rejected"));
    assert!(log.contains("kma: loaded name=kma-demo pages=5"));
    assert!(log.contains("kma: unload busy name=kma-demo refs=1"));
    assert!(log.contains("kma: unloaded name=kma-demo pages=5"));

    let mut stats_line = String::new();
    write!(&mut stats_line, "{}", manager.stats()).expect("stats display");
    assert!(stats_line.contains("loads=1"));
    assert!(stats_line.contains("active_modules=0"));

    let mut ring = KmaEventLog::with_capacity(2);
    ring.push(KmaEvent::LoadFailed);
    ring.push(KmaEvent::SignatureRejected);
    ring.push(KmaEvent::LoadFailed);
    assert_eq!(ring.len(), 2);
    assert_eq!(ring.dropped(), 1);
    assert_eq!(ring.last(), Some(&KmaEvent::LoadFailed));
}
