//! Batch 6 transaction-readiness focused tests: env registry, API/webhook matrix, SBOM/license crosswalk, evidence crosswalk, package completeness.

use std::path::Path;

fn repo_root() -> String {
    concat!(env!("CARGO_MANIFEST_DIR"), "/../..").to_string()
}
fn read_doc(name: &str) -> String {
    let p = format!("{}/docs/{}", repo_root(), name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("missing docs/{name}: {e} — path {p}"))
}

// --- env registry ---
#[test]
fn env_registry_exists_and_covers_required_vars() {
    let c = read_doc("ENVIRONMENT-VARIABLE-REGISTER.md");
    for v in [
        "DATABASE_URL",
        "REDIS_URL",
        "SOLANA_KEYPAIR",
        "STRIPE_API_KEY",
        "VAULT_ADDR",
        "EXECUTION_MODE",
    ] {
        assert!(
            c.contains(v),
            "ENVIRONMENT-VARIABLE-REGISTER.md missing {v}"
        );
    }
    assert!(c.contains("Required"), "must have Required column");
    assert!(c.contains("Secret"), "must have Secret column");
    assert!(
        c.contains("Failure Behavior") || c.contains("Failure"),
        "must document failure"
    );
    assert!(c.contains(".env.template"), "must reference .env.template");
}

#[test]
fn env_registry_distinguishes_secret_vs_non_secret() {
    let c = read_doc("ENVIRONMENT-VARIABLE-REGISTER.md");
    // secrets redacted in health_report
    assert!(
        c.contains("health_report") || c.contains("redact") || c.contains("Secret"),
        "should mention redaction"
    );
}

// --- API compatibility matrix ---
#[test]
fn api_compatibility_matrix_exists_and_lists_endpoints() {
    let c = read_doc("API-COMPATIBILITY-MATRIX.md");
    for needle in [
        "GET /health",
        "/api/saas/openapi.json",
        "/api/events",
        "saas-sdk",
        "0.1.0",
    ] {
        assert!(c.contains(needle), "API matrix missing {needle}");
    }
    assert!(
        c.contains("STABLE") || c.contains("Deprecated"),
        "must have status"
    );
    assert!(
        c.contains("Version") || c.contains("version"),
        "must mention version"
    );
}

#[test]
fn api_matrix_covers_websocket_deprecated_query() {
    let c = read_doc("API-COMPATIBILITY-MATRIX.md");
    assert!(
        c.contains("?key=") || c.contains("legacy"),
        "must document legacy websocket query"
    );
    assert!(
        c.contains("Authorization: Bearer") || c.contains("Bearer"),
        "must document header auth"
    );
}

// --- webhook compatibility matrix ---
#[test]
fn webhook_matrix_exists_and_covers_hmac_idempotency() {
    let c = read_doc("WEBHOOK-COMPATIBILITY-MATRIX.md");
    for needle in ["billing_webhook", "HMAC", "idempotency", "Stripe", "Paddle"] {
        assert!(c.contains(needle), "WEBHOOK matrix missing {needle}");
    }
    assert!(
        c.contains("EXTERNAL_REQUIRED") || c.contains("Fixture"),
        "must distinguish fixture vs live"
    );
    assert!(
        c.contains("provider_events") || c.contains("ProviderEvent"),
        "must mention provider_events"
    );
}

#[test]
fn webhook_matrix_distinguishes_fixture_vs_live() {
    let c = read_doc("WEBHOOK-COMPATIBILITY-MATRIX.md");
    assert!(
        c.contains("FIXTURE-TESTED") || c.contains("fixture"),
        "fixture-tested marker"
    );
    assert!(
        c.contains("EXTERNAL_REQUIRED") || c.contains("live"),
        "live marker"
    );
}

// --- SBOM / license crosswalk ---
//
// ONE canonical SBOM: `sbom.json` at the repository root, written by
// `scripts/generate-sbom.sh` and referenced by `scripts/verify-delivery.sh`,
// `docs/THIRD-PARTY-SOFTWARE-INVENTORY.md` and the release manifest. A second,
// byte-identical CycloneDX copy (`sbom.cyclonedx.json`) used to be emitted by
// the generator and asserted here; it was deleted because two SBOMs means two
// things to keep in sync and two things for a buyer to checksum. The canonical
// file is CycloneDX 1.5 (`bomFormat` + `components`), so nothing downstream
// lost a format — only a duplicate.
#[test]
fn sbom_license_crosswalk_files_exist() {
    let root = repo_root();
    assert!(
        Path::new(&format!("{root}/sbom.json")).exists(),
        "sbom.json missing"
    );
    assert!(
        Path::new(&format!("{root}/licenses.json")).exists(),
        "licenses.json missing"
    );
    assert!(
        !Path::new(&format!("{root}/sbom.cyclonedx.json")).exists(),
        "sbom.cyclonedx.json is a removed duplicate — sbom.json is the one canonical SBOM"
    );
    let lic = std::fs::read_to_string(format!("{root}/licenses.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&lic).unwrap();
    assert!(v.is_array(), "licenses.json should be array");
    assert!(
        v.as_array().unwrap().len() >= 100,
        "licenses.json should have many entries (707 expected)"
    );
    let sbom = std::fs::read_to_string(format!("{root}/sbom.json")).unwrap();
    let sv: serde_json::Value = serde_json::from_str(&sbom).unwrap();
    assert!(
        sv.get("components").is_some() || sv.get("bomFormat").is_some(),
        "sbom.json should have components/bomFormat"
    );
    // The canonical SBOM carries the CycloneDX envelope the deleted duplicate
    // used to provide, so dropping the duplicate dropped no format.
    assert_eq!(
        sv.get("bomFormat").and_then(|v| v.as_str()),
        Some("CycloneDX"),
        "sbom.json must be a CycloneDX document"
    );
    assert!(
        sv.get("components")
            .and_then(|v| v.as_array())
            .is_some_and(|c| !c.is_empty()),
        "sbom.json must list components"
    );
}

#[test]
fn third_party_inventory_and_compliance_docs_crosswalk() {
    let inv = read_doc("THIRD-PARTY-SOFTWARE-INVENTORY.md");
    let comp = read_doc("OPEN-SOURCE-COMPLIANCE.md");
    for needle in ["sbom.json", "licenses.json", "707"] {
        assert!(
            inv.contains(needle) || comp.contains(needle),
            "inventory/compliance missing {needle}"
        );
    }
    assert!(
        inv.contains("MIT") || inv.contains("Apache"),
        "must list licenses"
    );
    assert!(
        comp.contains("LEGAL_REVIEW_REQUIRED") || comp.contains("UNKNOWN"),
        "must flag unknown"
    );
    // crosswalk: sbom sha mentioned in inventory
    assert!(
        inv.contains("sha") || inv.contains("SHA256"),
        "inventory should mention sha"
    );
}

// --- evidence crosswalk ---
#[test]
fn evidence_crosswalk_exists_and_maps_claims() {
    let c = read_doc("FINAL-EVIDENCE-CROSSWALK.md");
    for needle in [
        "Tenant isolation",
        "Billing",
        "Custody",
        "22",
        "343",
        "101",
        "0.1.0",
    ] {
        assert!(
            c.contains(needle) || c.to_lowercase().contains(&needle.to_lowercase()),
            "crosswalk missing {needle}"
        );
    }
    assert!(
        c.contains("Source File") && c.contains("Test"),
        "must be table with Source File + Test"
    );
    assert!(
        c.contains("EXTERNAL_REQUIRED") || c.contains("PASS"),
        "must have status"
    );
    assert!(
        c.contains("FINAL-BUYER-GAP-LEDGER") || c.contains("external_validation"),
        "must crosswalk gaps"
    );
}

// --- package completeness ---
#[test]
fn package_completeness_buyer_rules_and_manifest() {
    // buyer_package_verify rules forbid target/node_modules/.git/.env
    let verify = std::fs::read_to_string(format!(
        "{}/crates/server/src/ops/buyer_package_verify.rs",
        repo_root()
    ))
    .unwrap();
    for pat in ["target/", "node_modules/", ".git/", ".env", "private_key"] {
        assert!(
            verify.contains(pat),
            "buyer_package_verify.rs missing forbidden {pat}"
        );
    }
    // release_manifest_verify has stale detection
    let manifest = std::fs::read_to_string(format!(
        "{}/crates/server/src/ops/release_manifest_verify.rs",
        repo_root()
    ))
    .unwrap();
    assert!(
        manifest.contains("stale_fields") && manifest.contains("verify_manifest_counts"),
        "release_manifest_verify incomplete"
    );
    // buyer-release layout if built, else script exists
    let root = repo_root();
    if Path::new(&format!("{root}/buyer-release")).exists() {
        let forbidden = ["target", ".git"];
        for f in forbidden {
            assert!(
                !Path::new(&format!("{root}/buyer-release/{f}")).exists(),
                "buyer-release should not contain {f}"
            );
        }
    } else {
        assert!(Path::new(&format!("{root}/scripts/build-release-package.sh")).exists());
    }
}

#[test]
fn all_25_batch6_docs_exist() {
    let expected = [
        "DATA-ROOM-INDEX.md",
        "ARCHITECTURE-OVERVIEW.md",
        "SECURITY-THREAT-MODEL.md",
        "SECURITY-CONTROLS-MATRIX.md",
        "PENETRATION-TEST-READINESS.md",
        "PRODUCTION-READINESS-MATRIX.md",
        "OPERATIONS-RUNBOOK.md",
        "INCIDENT-RESPONSE-RUNBOOK.md",
        "ROLLBACK-RUNBOOK.md",
        "DEPLOYMENT-ENVIRONMENT-MATRIX.md",
        "SECRETS-MANAGEMENT-MATRIX.md",
        "THIRD-PARTY-SOFTWARE-INVENTORY.md",
        "OPEN-SOURCE-COMPLIANCE.md",
        "IP-HANDOVER-CHECKLIST.md",
        "IP-OWNERSHIP-REGISTER.md",
        "TRADEMARK-DOMAIN-REGISTER.md",
        "ENVIRONMENT-VARIABLE-REGISTER.md",
        "API-COMPATIBILITY-MATRIX.md",
        "WEBHOOK-COMPATIBILITY-MATRIX.md",
        "BUYER-VERIFICATION-SCRIPT.md",
        "KNOWN-LIMITATIONS.md",
        "TRANSACTION-READINESS-REPORT.md",
        "FINAL-EVIDENCE-CROSSWALK.md",
        "RELEASE-NOTES-CURRENT.md",
        "BUILD-OUTPUT-HYGIENE-RESOLUTION.md",
    ];
    let root = repo_root();
    for doc in expected {
        assert!(
            Path::new(&format!("{root}/docs/{doc}")).exists(),
            "missing batch6 doc {doc}"
        );
        let content = std::fs::read_to_string(format!("{root}/docs/{doc}")).unwrap();
        assert!(content.len() > 200, "doc {doc} suspiciously small");
    }
    // total docs 95
    let count = std::fs::read_dir(format!("{root}/docs"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .map(|x| x == "md")
                .unwrap_or(false)
        })
        .count();
    // 2026-09-30: 101 -> 109 (PROMPT 5 §M evidence docs x7 +
    // CURRENT-BUYER-STATE.md). 2026-10-01: 109 -> 122 (PROMPT 6 §K
    // current-status family x9 + FORENSIC-SQL-RESEARCH +
    // BUSINESS-MATRIX + BUYER-PACKAGE-CONTENTS + FINAL-16-SECTION-RESULT).
    // 2026-10-10: 122 -> 155 (measured `ls docs/*.md` on the tree at 0e28a0d;
    // the release-manifest docs_files value was re-measured with it).
    // 2026-10-27: 155 -> 156 canonical docs after adding TENANT-ISOLATION.md.
    // 2026-10-28: the integration-cleanup baseline re-measured the merged
    // Batch 03 + Batch 04 tree at da0d937 and found three more top-level
    // documents. Bumping this pin is the deliberate act of acknowledging the
    // new document set.
    // Include the generated STATS.md in this total, as docs_files in the
    // release manifest does.
    // 2026-11-03: 167 -> 168 — EMAIL-DELIVERY.md documents the explicit
    // opt-in outbox dispatcher/provider setup; keep the test pin aligned
    // with the generated release-manifest docs_files count.
    // 2026-11-09: 168 -> 169 — OPEN-REMAINING.md is the machine-generated,
    // never-hand-edited list of every still-open item in
    // GAP-MISSING-FILES.md, so the count of what is left cannot drift from
    // the table it is derived from.
    // 2026-11-26: 169 -> 182 — batches 19-22 added the telegram panel/menu,
    // server data-plane, money-path and evidence-index documents. Measured
    // `ls docs/*.md` on the working tree at d9891d6 + batches 19-22; the
    // release-manifest docs_files value was re-measured with it. This pin had
    // not been bumped since 2026-11-09, so the contract test had been failing
    // unnoticed in every batch that did not run this target.
    assert_eq!(
        count, 182,
        "docs/*.md should equal the current document count (182)"
    );
}

#[test]
fn release_manifest_counts_and_version_are_current() {
    let root = repo_root();
    let manifest = std::fs::read_to_string(format!("{root}/release-manifest.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(v["version"], "0.1.0");
    // Manifest counts must track the tree, not a historical batch snapshot.
    let docs = std::fs::read_dir(format!("{root}/docs"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .map(|x| x == "md")
                .unwrap_or(false)
        })
        .count();
    let rust = walk_rs(&format!("{root}/crates"));
    let migrations = std::fs::read_dir(format!("{root}/crates/core/migrations"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .map(|x| x == "sql")
                .unwrap_or(false)
        })
        .count();
    // The remaining-work inventory must list EVERY row of the gap table:
    // a row (whatever its status) that cannot be found in the inventory doc
    // means work was silently dropped from the deliverable.
    let gap = std::fs::read_to_string(format!("{root}/GAP-MISSING-FILES.md")).unwrap();
    let inventory = std::fs::read_to_string(format!("{root}/docs/OPEN-REMAINING.md")).unwrap();
    let csv = std::fs::read_to_string(format!("{root}/docs/GAP-INVENTORY.csv")).unwrap();
    let mut counted = 0usize;
    for line in gap.lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim())
            .collect();
        if cells.len() < 2 {
            continue;
        }
        let (name, status) = (cells[0], cells[1]);
        if name.eq_ignore_ascii_case("area")
            || name.eq_ignore_ascii_case("work item")
            || status.eq_ignore_ascii_case("status")
            || status.is_empty()
            || status.chars().all(|c| c == '-' || c == ' ' || c == ':')
        {
            continue;
        }
        counted += 1;
        assert!(
            inventory.contains(name),
            "gap row is missing from docs/OPEN-REMAINING.md: {name}"
        );
        assert!(
            csv.contains(name),
            "gap row is missing from docs/GAP-INVENTORY.csv: {name}"
        );
    }
    // Every row lands in an explicit section, so the four buckets must add up.
    let mut sections = 0usize;
    for marker in [
        "## ২. OPEN",
        "## ৩. PARTIAL",
        "## ৪. অন্যান্য",
        "## ৭. পরিপূর্ণ সারণি",
    ] {
        assert!(
            inventory.contains(marker),
            "inventory lost the section marker {marker}"
        );
        sections += 1;
    }
    assert_eq!(sections, 4);
    assert!(
        counted >= 130,
        "the gap table should hold every tracked item, found {counted}"
    );
    assert!(
        inventory.contains(&format!("সব {counted} টি সারি")),
        "the appendix must state the exact number of rows it lists"
    );

    assert_eq!(v["docs_files"].as_u64().unwrap() as usize, docs);
    assert_eq!(v["rust_files"].as_u64().unwrap() as usize, rust);
    assert_eq!(v["migrations"].as_u64().unwrap() as usize, migrations);
    assert!(rust >= 343, "rust sources must not regress");
    assert!(migrations >= 22, "migrations must not regress");
}

/// Count every `.rs` file under `dir` (mirrors `find crates -name '*.rs'`).
fn walk_rs(dir: &str) -> usize {
    let mut n = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            n += walk_rs(&path.to_string_lossy());
        } else if path.extension().map(|x| x == "rs").unwrap_or(false) {
            n += 1;
        }
    }
    n
}
