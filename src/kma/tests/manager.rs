// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Host tests for the KmaManager lifecycle, quotas and instrumentation.

use alloc::string::String;

use crate::kma::*;
use crate::mem::PAGE_SIZE;
use crate::paging::PageTableEntry;

use super::support::*;

#[test]
fn manager_maps_w_x_and_unload_clears_everything() {
    let (mut pages, mut frames, root) = environment();
    let allocations_before = frames.allocated_count();
    let mut manager = KmaManager::new();
    let exports = base_exports();
    let mut copied = 0usize;
    let mut init_address = None;
    let mut init_context = None;
    let report = manager
        .load_with(
            DEMO,
            &mut pages,
            &mut frames,
            root,
            &DEFAULT_KEYRING,
            &exports,
            |_, _| copied += 1,
            |address, context| {
                init_address = Some(address);
                init_context = Some(*context);
                KMA_M0_MAGIC
            },
        )
        .expect("demo loads");
    assert_eq!(copied, 1);
    assert!(init_address.is_some_and(|address| address != 0));
    assert_eq!(
        init_context,
        Some(KmaContext {
            abi_major: 1,
            abi_minor: 0,
            flags: 0,
        })
    );
    assert_eq!(report.name, "kma-demo");
    assert_eq!(report.version, "0.1.0");
    assert_eq!(report.pages, 5);
    assert_eq!(report.relocations, 3);
    assert_eq!(report.init_result, KMA_M0_MAGIC);
    assert_eq!(report.base, KMA_IMAGE_BASE);
    assert!(manager.is_loaded("kma-demo"));
    assert_eq!(manager.stats().loads, 1);
    assert_eq!(manager.stats().active_modules, 1);
    assert_eq!(manager.stats().active_pages, 5);
    assert_eq!(manager.registry().image_pages("kma-demo"), Some(5));

    let base = report.base;
    let text = pages.leaf(root, base).expect("text mapped");
    assert!(text.is_present());
    assert!(!text.is_writable());
    assert_eq!(text.bits() & PageTableEntry::NO_EXECUTE, 0);
    let rodata = pages.leaf(root, base + PAGE_SIZE as u64).expect("rodata");
    assert!(!rodata.is_writable());
    assert_ne!(rodata.bits() & PageTableEntry::NO_EXECUTE, 0);
    let data = pages.leaf(root, base + 2 * PAGE_SIZE as u64).expect("data");
    assert!(data.is_writable());
    assert_ne!(data.bits() & PageTableEntry::NO_EXECUTE, 0);
    let bss = pages.leaf(root, base + 3 * PAGE_SIZE as u64).expect("bss");
    assert!(bss.is_writable());
    assert_ne!(bss.bits() & PageTableEntry::NO_EXECUTE, 0);
    let meta = pages.leaf(root, base + 4 * PAGE_SIZE as u64).expect("meta");
    assert!(!meta.is_writable());
    assert_ne!(meta.bits() & PageTableEntry::NO_EXECUTE, 0);
    assert_eq!(frames.allocated_count(), allocations_before + 8);
    assert!(pages.entry(root, PML4_SLOT).is_present());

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
    assert!(exited.is_none());
    assert!(manager.is_loaded("kma-demo"));
    assert_eq!(manager.state("kma-demo"), Some(KmaModuleState::Quiescing));
    assert!(pages.leaf(root, base).is_some());
    assert_eq!(manager.stats().busy_unloads, 1);

    manager.release(handle.clone()).expect("release");
    let unloaded = unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload succeeds");
    assert_eq!(unloaded.name, "kma-demo");
    assert_eq!(unloaded.pages, 5);
    assert_eq!(unloaded.base, base);
    assert!(exited.is_some_and(|address| address != 0));
    assert!(!manager.is_loaded("kma-demo"));
    assert_eq!(manager.state("kma-demo"), None);
    assert_eq!(pages.leaf(root, base), None);
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);
    assert_eq!(frames.allocated_count(), allocations_before);
    assert_eq!(frames.double_frees(), 0);
    assert_eq!(manager.stats().unloads, 1);
    assert_eq!(manager.stats().active_modules, 0);
    assert_eq!(manager.stats().active_pages, 0);
    assert_eq!(manager.stats().peak_modules, 1);
    assert_eq!(manager.stats().peak_pages, 5);

    let reloaded =
        load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root).expect("reload succeeds");
    assert_eq!(reloaded.base, KMA_IMAGE_BASE);
    assert_eq!(manager.release(handle), Err(KmaRegistryError::StaleHandle));
    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("second unload");
    assert_eq!(frames.allocated_count(), allocations_before);
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);
}

#[test]
fn manager_keeps_multiple_module_slots_independent() {
    let (mut pages, mut frames, root) = environment();
    let allocations_before = frames.allocated_count();
    let mut manager = KmaManager::new();
    let first =
        load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root).expect("first load");
    let second = load_with_mock(&mut manager, DEMO_IMPORTS, &mut pages, &mut frames, root)
        .expect("second load");
    assert_eq!(first.base, KMA_IMAGE_BASE);
    assert_eq!(second.base, KMA_IMAGE_BASE + KMA_SLOT_STRIDE);
    assert_eq!(manager.stats().active_modules, 2);
    assert_eq!(manager.stats().active_pages, first.pages + second.pages);
    assert!(pages.leaf(root, first.base).is_some());
    assert!(pages.leaf(root, second.base).is_some());
    let tables_before = pages.table_count();

    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload first");
    assert_eq!(pages.leaf(root, first.base), None);
    assert!(pages.leaf(root, second.base).is_some());
    assert!(pages.entry(root, PML4_SLOT).is_present());
    assert_eq!(manager.stats().active_modules, 1);
    assert_eq!(manager.stats().active_pages, second.pages);
    assert_eq!(
        frames.allocated_count(),
        allocations_before + second.pages + 3
    );

    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-demo-imports",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload second");
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);
    assert_eq!(manager.stats().active_modules, 0);
    assert_eq!(frames.allocated_count(), allocations_before);
    assert_eq!(frames.double_frees(), 0);
    assert!(pages.table_count() >= tables_before);
}

#[test]
fn manager_orders_dependency_unload_and_rejects_missing_dependency() {
    let base = base_fixture();
    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::new();
    let missing = load_with_mock(&mut manager, DEMO_DEPS, &mut pages, &mut frames, root);
    assert_eq!(
        missing,
        Err(KmaManagerError::Registry(KmaRegistryError::MissingModule(
            String::from("kma-base")
        )))
    );
    assert!(manager.registry().is_empty());
    assert_eq!(manager.stats().active_modules, 0);
    assert_eq!(frames.allocated_count(), 1);
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);

    let base_report =
        load_with_mock(&mut manager, &base, &mut pages, &mut frames, root).expect("base loads");
    let base_handle = manager.acquire("kma-base").expect("acquire base");
    manager.release(base_handle.clone()).expect("release base");
    let app_report =
        load_with_mock(&mut manager, DEMO_DEPS, &mut pages, &mut frames, root).expect("app loads");
    assert_eq!(base_report.name, "kma-base");
    assert_eq!(app_report.name, "kma-demo-deps");
    assert_eq!(
        manager.load_order("kma-demo-deps"),
        Ok(vec![
            String::from("kma-base"),
            String::from("kma-demo-deps")
        ])
    );
    let mut exited = None;
    assert_eq!(
        unload_with_mock(
            &mut manager,
            "kma-base",
            &mut pages,
            &mut frames,
            root,
            &mut exited
        ),
        Err(KmaManagerError::Registry(KmaRegistryError::HasDependents))
    );
    assert!(exited.is_none());
    assert_eq!(manager.state("kma-base"), Some(KmaModuleState::Loaded));
    assert!(pages.leaf(root, base_report.base).is_some());

    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-demo-deps",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload app");
    assert!(pages.leaf(root, base_report.base).is_some());
    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-base",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload base after app");
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);
    assert_eq!(manager.stats().loads, 2);
    assert_eq!(manager.stats().unloads, 2);
    assert_eq!(manager.stats().active_modules, 0);
    assert_eq!(frames.allocated_count(), 1);
    assert_eq!(frames.double_frees(), 0);

    load_with_mock(&mut manager, &base, &mut pages, &mut frames, root).expect("reload base");
    assert_eq!(
        manager.release(base_handle),
        Err(KmaRegistryError::StaleHandle)
    );
    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-base",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload reloaded base");
}

#[test]
fn manager_init_failure_rolls_back_registry_mapping_and_frames() {
    let (mut pages, mut frames, root) = environment();
    let allocations_before = frames.allocated_count();
    let mut manager = KmaManager::new();
    let exports = base_exports();
    let result = manager.load_with(
        DEMO,
        &mut pages,
        &mut frames,
        root,
        &DEFAULT_KEYRING,
        &exports,
        |_, _| {},
        |_, _| 0,
    );
    assert_eq!(
        result,
        Err(KmaManagerError::Load(KmaLoadError::InitFailed(0)))
    );
    assert!(manager.registry().is_empty());
    assert!(!manager.is_loaded("kma-demo"));
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);
    assert_eq!(pages.leaf(root, KMA_IMAGE_BASE), None);
    assert_eq!(frames.allocated_count(), allocations_before);
    assert_eq!(frames.double_frees(), 0);
    assert_eq!(manager.stats().loads, 0);
    assert_eq!(manager.stats().failed_loads, 1);
    assert_eq!(manager.stats().active_modules, 0);
    assert_eq!(manager.stats().active_pages, 0);

    let report = load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root)
        .expect("load after failed init succeeds");
    assert_eq!(report.name, "kma-demo");
    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("clean unload after retry");
    assert_eq!(frames.allocated_count(), allocations_before);
}

#[test]
fn manager_rolls_back_partial_mapping_failures() {
    for fail_after in 0..=10usize {
        let (mut pages, mut frames, root) = environment();
        let allocations_before = frames.allocated_count();
        let mut manager = KmaManager::new();
        frames.set_fail_after(Some(fail_after));
        let result = load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root);
        match result {
            Ok(_) => {
                assert!(
                    fail_after >= 8,
                    "unexpected success at fail_after={fail_after}"
                );
                frames.set_fail_after(None);
                let mut exited = None;
                unload_with_mock(
                    &mut manager,
                    "kma-demo",
                    &mut pages,
                    &mut frames,
                    root,
                    &mut exited,
                )
                .expect("unload after success");
            }
            Err(error) => {
                assert!(
                    fail_after < 8,
                    "unexpected failure at fail_after={fail_after}: {error:?}"
                );
                assert!(manager.registry().is_empty());
                assert_eq!(manager.stats().active_modules, 0);
                assert_eq!(manager.stats().active_pages, 0);
            }
        }
        frames.set_fail_after(None);
        assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);
        assert_eq!(pages.leaf(root, KMA_IMAGE_BASE), None);
        assert_eq!(frames.allocated_count(), allocations_before);
        assert_eq!(frames.double_frees(), 0);
    }
}
