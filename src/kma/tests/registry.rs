// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Host tests for KmaRegistry lifecycle, generations, dependencies and quotas.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ::kma::KMA_FLAG_NO_UNLOAD;

use crate::kma::*;

fn spec<'a>(name: &'a str, version: &'a str) -> KmaModuleSpec<'a> {
    KmaModuleSpec {
        name,
        version,
        dependencies: &[],
        flags: 0,
    }
}

#[test]
fn registry_validates_versions_and_load_order() {
    let mut registry = KmaRegistry::new();
    registry
        .register(spec("kma-base", "1.2.0"))
        .expect("register base");
    let app_dependencies = [("kma-base", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-app",
            version: "0.1.0",
            dependencies: &app_dependencies,
            flags: 0,
        })
        .expect("register app");

    assert_eq!(registry.len(), 2);
    assert!(!registry.is_empty());
    assert_eq!(
        registry.version("kma-base"),
        Some(::kma::Version::new(1, 2, 0))
    );
    assert_eq!(
        registry.load_dependency("kma-base", ">=1.0.0"),
        Ok(vec![String::from("kma-base")])
    );
    assert_eq!(
        registry.load_order("kma-app"),
        Ok(vec![String::from("kma-base"), String::from("kma-app")])
    );
    assert_eq!(
        registry.load_dependency("kma-base", "^2.0.0"),
        Err(KmaRegistryError::VersionMismatch {
            module: String::from("kma-base"),
            required: String::from("^2.0.0"),
            actual: String::from("1.2.0"),
        })
    );
    assert_eq!(
        registry.load_dependency("kma-absent", ">=1.0.0"),
        Err(KmaRegistryError::MissingModule(String::from("kma-absent")))
    );
    assert_eq!(
        registry.load_dependency("kma-base", "1.x"),
        Err(KmaRegistryError::BadRequirement(
            ::kma::SemverError::BadVersion
        ))
    );
}

#[test]
fn registry_detects_cycles_and_missing_dependencies() {
    let mut registry = KmaRegistry::new();
    let a_dependencies = [("kma-b", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-a",
            version: "1.0.0",
            dependencies: &a_dependencies,
            flags: 0,
        })
        .expect("register a");
    let b_dependencies = [("kma-a", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-b",
            version: "1.0.0",
            dependencies: &b_dependencies,
            flags: 0,
        })
        .expect("register b");
    assert!(matches!(
        registry.load_order("kma-a"),
        Err(KmaRegistryError::Cycle(_))
    ));

    let mut registry = KmaRegistry::new();
    let missing_dependency = [("kma-missing", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-orphan",
            version: "1.0.0",
            dependencies: &missing_dependency,
            flags: 0,
        })
        .expect("register orphan");
    assert_eq!(
        registry.load_order("kma-orphan"),
        Err(KmaRegistryError::MissingDependency(String::from(
            "kma-missing"
        )))
    );

    let mut registry = KmaRegistry::new();
    let self_dependency = [("kma-self", ">=1.0.0")];
    assert_eq!(
        registry.register(KmaModuleSpec {
            name: "kma-self",
            version: "1.0.0",
            dependencies: &self_dependency,
            flags: 0,
        }),
        Err(KmaRegistryError::Cycle(String::from("kma-self")))
    );
}

#[test]
fn registry_reference_counts_block_unload() {
    let mut registry = KmaRegistry::new();
    registry
        .register(spec("kma-base", "1.0.0"))
        .expect("register base");

    let first = registry.acquire("kma-base").expect("first acquire");
    let second = registry.acquire("kma-base").expect("second acquire");
    assert_eq!(registry.refcount("kma-base"), Some(2));
    assert_eq!(registry.unload("kma-base"), Err(KmaRegistryError::Busy(2)));
    assert_eq!(registry.state("kma-base"), Some(KmaModuleState::Quiescing));
    assert_eq!(
        registry.acquire("kma-base"),
        Err(KmaRegistryError::Quiescing)
    );

    registry.release(first.clone()).expect("release first");
    assert_eq!(registry.refcount("kma-base"), Some(1));
    registry.release(second).expect("release second");
    assert_eq!(registry.refcount("kma-base"), Some(0));
    assert_eq!(registry.release(first), Err(KmaRegistryError::StaleHandle));

    registry.complete_unload("kma-base").expect("unload base");
    assert_eq!(registry.state("kma-base"), None);
    assert_eq!(registry.refcount("kma-base"), None);
}

#[test]
fn registry_quiescence_rejects_new_references() {
    let mut registry = KmaRegistry::new();
    registry
        .register(spec("kma-base", "1.0.0"))
        .expect("register base");

    let handle = registry.acquire("kma-base").expect("acquire");
    registry.request_unload("kma-base").expect("request unload");
    assert_eq!(registry.state("kma-base"), Some(KmaModuleState::Quiescing));
    assert_eq!(
        registry.acquire("kma-base"),
        Err(KmaRegistryError::Quiescing)
    );
    assert_eq!(
        registry.complete_unload("kma-base"),
        Err(KmaRegistryError::Busy(1))
    );
    registry.release(handle).expect("release");
    registry
        .complete_unload("kma-base")
        .expect("complete unload");
    assert!(registry.is_empty());
}

#[test]
fn registry_rejects_unload_with_dependents_or_no_unload() {
    let mut registry = KmaRegistry::new();
    registry
        .register(spec("kma-base", "1.0.0"))
        .expect("register base");
    let app_dependencies = [("kma-base", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-app",
            version: "1.0.0",
            dependencies: &app_dependencies,
            flags: 0,
        })
        .expect("register app");

    assert_eq!(
        registry.request_unload("kma-base"),
        Err(KmaRegistryError::HasDependents)
    );
    assert_eq!(
        registry.dependents("kma-base").collect::<Vec<_>>(),
        vec!["kma-app"]
    );
    registry.unload("kma-app").expect("unload app");
    registry.unload("kma-base").expect("unload base");

    registry
        .register(KmaModuleSpec {
            name: "kma-pinned",
            version: "1.0.0",
            dependencies: &[],
            flags: KMA_FLAG_NO_UNLOAD,
        })
        .expect("register pinned");
    assert_eq!(
        registry.unload("kma-pinned"),
        Err(KmaRegistryError::NoUnload)
    );
    assert_eq!(registry.state("kma-pinned"), Some(KmaModuleState::Loaded));
}

#[test]
fn registry_rejects_stale_handles_after_reload() {
    let mut registry = KmaRegistry::new();
    registry
        .register(spec("kma-base", "1.0.0"))
        .expect("register base");
    let handle = registry.acquire("kma-base").expect("acquire");
    let first_generation = registry.generation("kma-base");
    registry.release(handle.clone()).expect("release");
    registry.unload("kma-base").expect("unload");

    registry
        .register(spec("kma-base", "2.0.0"))
        .expect("re-register base");
    assert_eq!(registry.release(handle), Err(KmaRegistryError::StaleHandle));
    assert_eq!(
        registry.version("kma-base"),
        Some(::kma::Version::new(2, 0, 0))
    );
    assert_ne!(registry.generation("kma-base"), first_generation);
}

#[test]
fn registry_request_unload_is_idempotent_and_complete_is_strict() {
    let mut registry = KmaRegistry::new();
    registry
        .register(spec("kma-base", "1.0.0"))
        .expect("register base");
    assert_eq!(
        registry.complete_unload("kma-base"),
        Err(KmaRegistryError::NotQuiescing)
    );
    registry.request_unload("kma-base").expect("first request");
    registry
        .request_unload("kma-base")
        .expect("second request is idempotent");
    assert_eq!(registry.state("kma-base"), Some(KmaModuleState::Quiescing));
    registry
        .complete_unload("kma-base")
        .expect("complete unload");
    assert_eq!(
        registry.complete_unload("kma-base"),
        Err(KmaRegistryError::MissingModule(String::from("kma-base")))
    );
    assert_eq!(
        registry.request_unload("kma-base"),
        Err(KmaRegistryError::MissingModule(String::from("kma-base")))
    );
}

#[test]
fn registry_dependency_chain_unloads_in_reverse_order() {
    let mut registry = KmaRegistry::new();
    registry.register(spec("kma-base", "1.0.0")).expect("base");
    let mid_dependencies = [("kma-base", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-mid",
            version: "1.0.0",
            dependencies: &mid_dependencies,
            flags: 0,
        })
        .expect("mid");
    let top_dependencies = [("kma-mid", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-top",
            version: "1.0.0",
            dependencies: &top_dependencies,
            flags: 0,
        })
        .expect("top");
    assert_eq!(
        registry.load_order("kma-top"),
        Ok(vec![
            String::from("kma-base"),
            String::from("kma-mid"),
            String::from("kma-top"),
        ])
    );
    assert_eq!(
        registry.unload("kma-base"),
        Err(KmaRegistryError::HasDependents)
    );
    assert_eq!(
        registry.unload("kma-mid"),
        Err(KmaRegistryError::HasDependents)
    );
    registry.unload("kma-top").expect("unload top");
    assert_eq!(
        registry.unload("kma-base"),
        Err(KmaRegistryError::HasDependents)
    );
    registry.unload("kma-mid").expect("unload mid");
    registry.unload("kma-base").expect("unload base");
    assert!(registry.is_empty());
}

#[test]
fn registry_enforces_module_name_and_page_quotas() {
    let quotas = KmaQuotas {
        max_modules: 2,
        max_image_pages_per_module: 8,
        max_total_image_pages: 12,
        max_name_len: 8,
        max_dependencies: 1,
    };
    let mut registry = KmaRegistry::with_quotas(quotas);
    assert_eq!(registry.quotas(), quotas);
    assert_eq!(
        registry.register_with_pages(spec("kma-toolong", "1.0.0"), 1),
        Err(KmaRegistryError::Quota(KmaQuotaError::NameTooLong {
            limit: 8,
            actual: 11,
        }))
    );
    assert_eq!(
        registry.register_with_pages(spec("kma-base", "1.0.0"), 9),
        Err(KmaRegistryError::Quota(
            KmaQuotaError::ImagePagesPerModule {
                limit: 8,
                actual: 9,
            }
        ))
    );
    registry
        .register_with_pages(spec("kma-base", "1.0.0"), 7)
        .expect("base");
    assert_eq!(registry.image_pages("kma-base"), Some(7));
    assert_eq!(registry.total_image_pages(), 7);
    assert_eq!(
        registry.register_with_pages(spec("kma-mid", "1.0.0"), 6),
        Err(KmaRegistryError::Quota(KmaQuotaError::TotalImagePages {
            limit: 12,
            used: 7,
            requested: 6,
        }))
    );
    registry
        .register_with_pages(spec("kma-mid", "1.0.0"), 5)
        .expect("mid fits exactly");
    assert_eq!(registry.total_image_pages(), 12);
    assert_eq!(
        registry.register_with_pages(spec("kma-top", "1.0.0"), 1),
        Err(KmaRegistryError::Quota(KmaQuotaError::TooManyModules {
            limit: 2,
            actual: 3,
        }))
    );
    let too_many_dependencies = [("kma-base", ">=1.0.0"), ("kma-mid", ">=1.0.0")];

    let mut dependencies_registry = KmaRegistry::with_quotas(quotas);
    registry.unload("kma-mid").expect("unload mid");
    assert_eq!(registry.total_image_pages(), 7);
    assert_eq!(
        dependencies_registry.register(KmaModuleSpec {
            name: "kma-dep",
            version: "1.0.0",
            dependencies: &too_many_dependencies,
            flags: 0,
        }),
        Err(KmaRegistryError::Quota(
            KmaQuotaError::TooManyDependencies {
                limit: 1,
                actual: 2,
            }
        ))
    );
}

#[test]
fn registry_rollback_load_removes_registration_without_reusing_generation() {
    let mut registry = KmaRegistry::new();
    registry
        .register_with_pages(spec("kma-bad", "1.0.0"), 5)
        .expect("register");
    let generation = registry.generation("kma-bad");
    let handle = registry.acquire("kma-bad").expect("acquire");
    assert_eq!(
        registry.rollback_load("kma-bad"),
        Err(KmaRegistryError::Busy(1))
    );
    registry.release(handle).expect("release");
    registry.rollback_load("kma-bad").expect("rollback");
    assert!(registry.is_empty());
    assert_eq!(registry.total_image_pages(), 0);
    registry
        .register_with_pages(spec("kma-bad", "1.0.0"), 5)
        .expect("re-register");
    assert_ne!(registry.generation("kma-bad"), generation);
    assert_eq!(
        registry.rollback_load("missing"),
        Err(KmaRegistryError::MissingModule(String::from("missing")))
    );
}
