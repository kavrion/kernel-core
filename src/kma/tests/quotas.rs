// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Host tests for KMA manager quotas and root/window validation.

use crate::kma::*;
use crate::paging::PageTableEntry;

use super::support::*;

#[test]
fn manager_enforces_module_name_pages_and_dependency_quotas() {
    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::with_quotas(KmaQuotas {
        max_modules: 1,
        ..KmaQuotas::default()
    });
    load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root).expect("first module");
    let rejected = load_with_mock(&mut manager, DEMO_IMPORTS, &mut pages, &mut frames, root);
    assert_eq!(
        rejected,
        Err(KmaManagerError::Load(KmaLoadError::Quota(
            KmaQuotaError::TooManyModules {
                limit: 1,
                actual: 2
            }
        )))
    );
    assert_eq!(manager.stats().quota_rejections, 1);
    assert_eq!(manager.stats().active_modules, 1);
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
    load_with_mock(&mut manager, DEMO_IMPORTS, &mut pages, &mut frames, root)
        .expect("second module fits after unload");

    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::with_quotas(KmaQuotas {
        max_name_len: 4,
        ..KmaQuotas::default()
    });
    assert_eq!(
        load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root),
        Err(KmaManagerError::Load(KmaLoadError::Quota(
            KmaQuotaError::NameTooLong {
                limit: 4,
                actual: 8
            }
        )))
    );
    assert_eq!(manager.stats().quota_rejections, 1);
    assert_eq!(frames.allocated_count(), 1);
    assert_eq!(pages.entry(root, PML4_SLOT).bits(), 0);

    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::with_quotas(KmaQuotas {
        max_image_pages_per_module: 4,
        ..KmaQuotas::default()
    });
    assert_eq!(
        load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root),
        Err(KmaManagerError::Load(KmaLoadError::Quota(
            KmaQuotaError::ImagePagesPerModule {
                limit: 4,
                actual: 5
            }
        )))
    );
    assert_eq!(manager.stats().quota_rejections, 1);
    assert_eq!(frames.allocated_count(), 1);

    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::with_quotas(KmaQuotas {
        max_total_image_pages: 9,
        ..KmaQuotas::default()
    });
    load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root).expect("base within total");
    assert_eq!(
        load_with_mock(&mut manager, DEMO_IMPORTS, &mut pages, &mut frames, root),
        Err(KmaManagerError::Load(KmaLoadError::Quota(
            KmaQuotaError::TotalImagePages {
                limit: 9,
                used: 5,
                requested: 5,
            }
        )))
    );
    assert_eq!(manager.stats().active_pages, 5);
    assert_eq!(manager.registry().total_image_pages(), 5);
    let mut exited = None;
    unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload base");
    load_with_mock(&mut manager, DEMO_IMPORTS, &mut pages, &mut frames, root)
        .expect("imports now fit");

    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::with_quotas(KmaQuotas {
        max_dependencies: 0,
        ..KmaQuotas::default()
    });
    assert_eq!(
        load_with_mock(&mut manager, DEMO_DEPS, &mut pages, &mut frames, root),
        Err(KmaManagerError::Load(KmaLoadError::Quota(
            KmaQuotaError::TooManyDependencies {
                limit: 0,
                actual: 1,
            }
        )))
    );
    assert_eq!(manager.stats().quota_rejections, 1);
    assert_eq!(frames.allocated_count(), 1);
}

#[test]
fn manager_rejects_wrong_root_and_preoccupied_window() {
    let (mut pages, mut frames, root) = environment();
    let mut manager = KmaManager::new();
    load_with_mock(&mut manager, DEMO, &mut pages, &mut frames, root).expect("load demo");
    let mut other_pages = MockPages::new();
    let mut other_frames = MockFrames::new(0x800, 64);
    let other_root = other_pages.root(&mut other_frames);
    let mut exited = None;
    assert_eq!(
        unload_with_mock(
            &mut manager,
            "kma-demo",
            &mut other_pages,
            &mut other_frames,
            other_root,
            &mut exited
        ),
        Err(KmaManagerError::InvalidRoot)
    );
    assert!(exited.is_none());
    assert!(manager.is_loaded("kma-demo"));
    unload_with_mock(
        &mut manager,
        "kma-demo",
        &mut pages,
        &mut frames,
        root,
        &mut exited,
    )
    .expect("unload with correct root");

    // A root that already has PML4[288] populated is not stolen.
    let (mut occupied_pages, mut occupied_frames, occupied_root) = environment();
    let occupied_entry = PageTableEntry::from_bits(0x1234_5000 | PageTableEntry::PRESENT);
    occupied_pages.fill_table(occupied_root, occupied_entry);
    let mut manager = KmaManager::new();
    assert_eq!(
        load_with_mock(
            &mut manager,
            DEMO,
            &mut occupied_pages,
            &mut occupied_frames,
            occupied_root
        ),
        Err(KmaManagerError::Load(KmaLoadError::Unsupported(
            "KMA window already mapped"
        )))
    );
    assert!(manager.registry().is_empty());
    assert_eq!(occupied_frames.allocated_count(), 1);
}
