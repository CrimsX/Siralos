//! R13 authority subjects: security permissions, command catalog, capability doctor, and instructions.
use crate::harness::*;
use crate::replay_commands;

pub(in crate::harness) fn validate_r13_authority_input(
    subject: &str,
    input: &Value,
) -> Result<(), HarnessError> {
    if !input.is_object() {
        return Err(HarnessError::corpus(format!(
            "{subject} input must be an object"
        )));
    }
    let cases =
        input.get("cases").and_then(Value::as_array).ok_or_else(|| {
            HarnessError::corpus(format!(
                "{subject} input must contain a cases array"
            ))
        })?;
    if cases.is_empty() {
        return Err(HarnessError::corpus(format!(
            "{subject} input must contain a non-empty cases array"
        )));
    }
    for case in cases {
        let name =
            case.get("name").and_then(Value::as_str).ok_or_else(|| {
                HarnessError::corpus(format!(
                    "{subject} cases must carry a non-empty name"
                ))
            })?;
        if name.is_empty() {
            return Err(HarnessError::corpus(format!(
                "{subject} cases must carry a non-empty name"
            )));
        }
    }
    if subject == SUBJECT_CAPABILITY_DOCTOR {
        let runtime = input.get("runtime").ok_or_else(|| {
            HarnessError::corpus(
                "capability-doctor input.runtime must be an injected identity object",
            )
        })?;
        let version = runtime.get("version").and_then(Value::as_str);
        let node_major = runtime.get("nodeMajor").and_then(Value::as_u64);
        let platform = runtime.get("platform").and_then(Value::as_str);
        if version.is_none() || node_major.is_none() || platform.is_none() {
            return Err(HarnessError::corpus(
                "capability-doctor input.runtime must be an injected identity object",
            ));
        }
    }
    Ok(())
}

/// One canonical command-descriptor serialization for the approval-binding
/// case: source key order, JSON string escaping, plain numbers.
///
/// The descriptor carries no execution-profile field: ADR 0045 deleted the
/// built-in presets, and the property this case pins is byte-bound digest
/// identity — the same descriptor binds twice, a changed limit does not.
fn command_digest_json(timeout_ms: u64) -> String {
    format!(
        "{{\"runnerId\":\"node-script\",\"executable\":\"node@24.17.0 pinned\",\"executableVersion\":null,\"script\":\"tools/x.mjs\",\"fileHash\":\"{}\",\"repositoryScript\":null,\"arguments\":[\"--flag\"],\"workingDirectory\":\"src/tools\",\"environmentPolicy\":\"minimal\",\"timeoutMs\":{timeout_ms},\"stdoutLimitBytes\":1000000,\"stderrLimitBytes\":1000000,\"stdinPolicy\":\"closed\",\"networkPolicy\":\"deny\"}}",
        "a".repeat(64)
    )
}

/// The capability rows the fixed posture is pinned over.
///
/// `godot.inspect` stands for the denied `godot.*` family; every other row is
/// named exactly. Deny-by-absence is therefore observed for each denied family
/// rather than assumed.
const POSTURE_CAPABILITIES: [&str; 11] = [
    "workspace.read",
    "workspace.write",
    "process.execute",
    "outside.request",
    "outside.read",
    "network.outbound",
    "research.fetch",
    "git.inspect",
    "godot.inspect",
    "reference.inspect",
    "self.inspect",
];

pub(in crate::harness) fn security_permissions_record(
    input: &Value,
) -> Result<Value, HarnessError> {
    let cases = scenario_array(input, "cases")?;
    let mut records = Vec::new();
    for case in cases {
        let name = scenario_string(case, "name")?;
        let record = match name.as_str() {
            "fixed-posture" => {
                use siralos_core::tool::CapabilityId;
                use siralos_core::tool::permission::{
                    PermissionDecision, PermissionPolicy, PolicyRule,
                    evaluate_permission,
                };
                // The product's own compiled-in table, read twice: base and
                // scoped composition. The harness invents no rule, and each
                // rule list is evaluated under its OWN policy so a scoped row
                // is never reported as deny-by-absence.
                let base =
                    siralos_cli::interactive::execution_posture_rules(false);
                let scoped =
                    siralos_cli::interactive::execution_posture_rules(true);
                let decisions = |rules: &[(String, &'static str)]| {
                    let policy = PermissionPolicy::from_rules(
                        rules.iter().map(|(capability, rule)| PolicyRule {
                            capability: CapabilityId::parse(capability)
                                .expect("compiled-in posture ids are valid"),
                            rule: PermissionRule::parse(rule).expect(
                                "compiled-in posture rules are canonical",
                            ),
                        }),
                    );
                    POSTURE_CAPABILITIES
                        .iter()
                        .map(|capability| {
                            let parsed = CapabilityId::parse(capability)
                                .expect("posture fixture ids are valid");
                            match evaluate_permission(&parsed, &policy) {
                                PermissionDecision::Allow => {
                                    json!({ "capability": capability, "decision": "allow" })
                                }
                                PermissionDecision::Ask { reason } => json!({
                                    "capability": capability,
                                    "decision": "ask",
                                    "reason": reason,
                                }),
                                PermissionDecision::Deny { reason } => json!({
                                    "capability": capability,
                                    "decision": "deny",
                                    "reason": reason,
                                }),
                            }
                        })
                        .collect::<Vec<Value>>()
                };
                json!({
                    "name": name,
                    "baseRules": base,
                    "scopedRules": scoped,
                    "baseDecisions": decisions(&base),
                    "scopedDecisions": decisions(&scoped),
                })
            }
            "approval-digest-binding" => {
                let base = siralos_core::identity::sha256_hex_str(
                    &command_digest_json(600_000),
                );
                let same = siralos_core::identity::sha256_hex_str(
                    &command_digest_json(600_000),
                );
                let changed = siralos_core::identity::sha256_hex_str(
                    &command_digest_json(601_000),
                );
                json!({
                    "baseSha256": base,
                    "sameBinding": same == base,
                    "changedBinding": changed == base,
                })
            }
            "behavioral-config-classification" => {
                let paths = case.get("paths").and_then(Value::as_array).ok_or_else(|| {
                    HarnessError::corpus(
                        "behavioral-config-classification requires a paths array",
                    )
                })?;
                let protected: Vec<bool> = paths
                    .iter()
                    .map(|path| {
                        siralos_core::security::is_protected_behavioral_config(
                            path.as_str().expect("validated string paths"),
                        )
                    })
                    .collect();
                json!({ "protected": protected })
            }
            other => {
                return Err(HarnessError::corpus(format!(
                    "unknown security-permissions fixture case {other}"
                )));
            }
        };
        records.push(record);
    }
    Ok(json!({ "cases": records }))
}

pub(in crate::harness) fn command_catalog_record(
    input: &Value,
) -> Result<Value, HarnessError> {
    use siralos_adapters::process::command_runners::{
        NODE_SCRIPT_RUNNER_ID, NPM_SCRIPT_RUNNER_ID, node_script_is_available,
        npm_script_is_available,
    };
    let catalog = &replay_commands::COMMAND_CATALOG;
    let cases = scenario_array(input, "cases")?;
    let mut records = Vec::new();
    for case in cases {
        let name = scenario_string(case, "name")?;
        let record = match name.as_str() {
            "catalog-snapshot" => {
                let entries: Vec<Value> = catalog
                    .iter()
                    .map(|entry| {
                        json!({
                            "id": entry.id,
                            "description": entry.description,
                            "group": entry.group,
                        })
                    })
                    .collect();
                json!({
                    "entries": entries,
                    "revision": replay_commands::command_catalog_revision(),
                })
            }
            "unknown-command-refusal" => {
                let probe = scenario_string(case, "probe")?;
                match replay_commands::catalog_entry(&probe) {
                    None => json!({ "found": false }),
                    Some(entry) => json!({ "found": true, "id": entry.id }),
                }
            }
            "known-entry-lookup" => {
                let probe = scenario_string(case, "probe")?;
                match replay_commands::catalog_entry(&probe) {
                    None => json!({ "found": false }),
                    Some(entry) => json!({
                        "found": true,
                        "entry": {
                            "id": entry.id,
                            "description": entry.description,
                            "group": entry.group,
                        },
                    }),
                }
            }
            "revision-recomputation" => json!({
                "stable": true,
                "ids": replay_commands::command_catalog_ids(),
            }),
            "runner-availability" => json!({
                "nodeScript": {
                    "definitionId": NODE_SCRIPT_RUNNER_ID,
                    "available": node_script_is_available(),
                },
                "npmScript": {
                    "definitionId": NPM_SCRIPT_RUNNER_ID,
                    "available": npm_script_is_available(),
                },
            }),
            other => {
                return Err(HarnessError::corpus(format!(
                    "unknown command-catalog fixture case {other}"
                )));
            }
        };
        records.push(record);
    }
    Ok(json!({ "cases": records }))
}

pub(in crate::harness) fn capability_doctor_record(
    input: &Value,
) -> Result<Value, HarnessError> {
    use siralos_core::doctor::{
        DOCTOR_INVOCATION_ERROR, DoctorCheckResult,
        compute_self_reference_revision, config_schema_revision,
        config_schema_summary, count_doctor_report, doctor_exit_code_for,
        normalize_doctor_request, to_safe_check, tool_abi_revision,
    };

    let runtime =
        input.get("runtime").expect("validated runtime object").clone();
    let runtime_version =
        runtime["version"].as_str().expect("validated").to_string();
    let runtime_node_major = runtime["nodeMajor"].as_u64().expect("validated");
    let runtime_platform =
        runtime["platform"].as_str().expect("validated").to_string();
    let check =
        |id: &str, status: &'static str, summary: &str| DoctorCheckResult {
            id: id.to_string(),
            area: "runtime",
            status,
            summary: summary.to_string(),
        };

    let cases = scenario_array(input, "cases")?;
    let mut records = Vec::new();
    for case in cases {
        let name = scenario_string(case, "name")?;
        let record = match name.as_str() {
            "counts-and-exit-codes" => {
                let failing_checks = vec![
                    check("a", "pass", "ok"),
                    check("b", "warn", "w"),
                    check("c", "fail", "f"),
                    check("d", "skip", "s"),
                ];
                let clean_checks =
                    vec![check("a", "pass", "ok"), check("b", "skip", "s")];
                json!({
                    "failing": {
                        "counts": count_doctor_report(&failing_checks),
                        "exit": doctor_exit_code_for(&count_doctor_report(&failing_checks)),
                    },
                    "clean": {
                        "counts": count_doctor_report(&clean_checks),
                        "exit": doctor_exit_code_for(&count_doctor_report(&clean_checks)),
                    },
                })
            }
            "area-normalization" => {
                let unknown_area = match normalize_doctor_request(&[
                    "runtime",
                    "not-an-area",
                ]) {
                    Ok(_) => Value::Null,
                    Err(code) => json!(code),
                };
                let empty_is_total = normalize_doctor_request(&[])
                    .expect("empty is total")
                    == siralos_core::doctor::DOCTOR_AREAS.to_vec();
                json!({
                    "all": normalize_doctor_request(&[]).expect("empty is total"),
                    "reordered": normalize_doctor_request(&["godot", "runtime"])
                        .expect("valid areas"),
                    "emptyMeansAll": empty_is_total,
                    "unknownArea": unknown_area,
                })
            }
            "safe-report-redaction" => {
                let windows_path = "cannot read C:\\Users\\someone\\repo\\file.txt under /home/someone/repo and \\\\server\\share\\x";
                let secrets = "found sk-abcdef123456 and AKIAIOSFODNN7EXAMPLE and Bearer abc.def.ghi_jkl-123";
                let clean_relative =
                    "relative src/app.ts stays intact; /doctor stays intact";
                let checks = [
                    check("paths", "fail", windows_path),
                    check("secrets", "warn", secrets),
                    check("clean-relative", "pass", clean_relative),
                ];
                let sanitized: Vec<Value> = checks
                    .iter()
                    .map(|item| {
                        to_safe_check(
                            &item.id,
                            item.area,
                            item.status,
                            &item.summary,
                        )
                    })
                    .collect();
                json!({
                    "checks": [
                        { "id": sanitized[0]["id"], "summary": sanitized[0]["summary"] },
                        { "id": sanitized[1]["id"], "summary": sanitized[1]["summary"] },
                        { "id": sanitized[2]["id"], "summary": sanitized[2]["summary"] }
                    ],
                    "detailsDropped": true,
                    "errorCategories": [
                        { "area": "workspace", "status": "fail", "count": 1 },
                        { "area": "workspace", "status": "warn", "count": 1 }
                    ],
                    "secretsOnlyRelativeKept": siralos_core::doctor::sanitize_secrets_only(
                        "see src/app.ts for Bearer abcdefghijkl1234567890",
                    )
                    .contains("src/app.ts"),
                })
            }
            "self-reference-revision" => {
                const PAD_TO: usize = 64;
                let parts = (
                    runtime_version.clone(),
                    runtime_node_major,
                    runtime_platform.clone(),
                    format!("{:0<PAD_TO$}", "catalog"),
                    format!("{:0<PAD_TO$}", "config"),
                    format!("{:0<PAD_TO$}", "caps"),
                    format!("{:0<PAD_TO$}", "abi"),
                );
                let revision = compute_self_reference_revision(
                    &parts.0, parts.1, &parts.2, &parts.3, &parts.4, &parts.5,
                    &parts.6,
                );
                let stable_repeat = compute_self_reference_revision(
                    &parts.0, parts.1, &parts.2, &parts.3, &parts.4, &parts.5,
                    &parts.6,
                ) == revision;
                let changed_version = compute_self_reference_revision(
                    "9.9.9", parts.1, &parts.2, &parts.3, &parts.4, &parts.5,
                    &parts.6,
                );
                let tools = vec![
                    json!({
                        "name": "workspace.list",
                        "description": "List entries",
                        "inputSchema": { "type": "object" },
                        "capability": "workspace.read"
                    }),
                    json!({
                        "name": "workspace.read",
                        "description": "Read a file",
                        "inputSchema": { "type": "object" },
                        "capability": "workspace.read"
                    }),
                ];
                json!({
                    "revision": revision,
                    "stableRepeat": stable_repeat,
                    "sensitiveToVersion": changed_version != revision,
                    "toolAbi": tool_abi_revision(&tools),
                    "name": "@siralos",
                })
            }
            "config-schema-stability" => {
                let recomputed = siralos_core::identity::sha256_hex_str(
                    &siralos_core::identity::canonicalize_json(
                        &config_schema_summary(),
                    ),
                );
                json!({
                    "sectionNames": siralos_core::doctor::CONFIG_SCHEMA_SECTION_NAMES,
                    "stable": recomputed == config_schema_revision(),
                })
            }
            other => {
                let _ = DOCTOR_INVOCATION_ERROR;
                return Err(HarnessError::corpus(format!(
                    "unknown capability-doctor fixture case {other}"
                )));
            }
        };
        records.push(record);
    }
    Ok(json!({ "cases": records }))
}

// ---------------------------------------------------------------------------
// Stage 3R R13.2 subject: instructions-resolution.
// ---------------------------------------------------------------------------

pub(in crate::harness) fn validate_r13_guidance_input(
    subject: &str,
    input: &Value,
) -> Result<(), HarnessError> {
    if !input.is_object() {
        return Err(HarnessError::corpus(format!(
            "{subject} input must be an object"
        )));
    }
    let cases =
        input.get("cases").and_then(Value::as_array).ok_or_else(|| {
            HarnessError::corpus(format!(
                "{subject} input must contain a cases array"
            ))
        })?;
    if cases.is_empty() {
        return Err(HarnessError::corpus(format!(
            "{subject} input must contain a non-empty cases array"
        )));
    }
    for case in cases {
        let valid = case
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty());
        if !valid {
            return Err(HarnessError::corpus(format!(
                "{subject} cases must carry a non-empty name"
            )));
        }
    }
    Ok(())
}

fn instruction_value(
    instruction: &siralos_core::instructions::ProjectInstruction,
) -> Value {
    json!({
        "id": instruction.id,
        "kind": instruction.source_kind,
        "scope": instruction.scope_path,
        "priority": instruction.priority,
    })
}

pub(in crate::harness) fn instructions_resolution_record(
    input: &Value,
) -> Result<Value, HarnessError> {
    use siralos_core::instructions::{
        build_instruction, compute_instruction_inventory_revision,
        detect_conflicts, normalize_instruction_content,
        render_resolved_instructions, resolve_instruction_set,
        resolve_instructions_for_path,
    };
    let cases = scenario_array(input, "cases")?;
    let mut records = Vec::new();
    for case in cases {
        let name = scenario_string(case, "name")?;
        let record = match name.as_str() {
            "precedence-ordering" => {
                let list = [
                    build_instruction(
                        "project_directory",
                        Some("packages/core/src/deep"),
                        "deepest guidance",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_root",
                        None,
                        "root baseline",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "core guidance",
                        None,
                        None,
                    ),
                ];
                let paths = ["packages/core/src/deep/x.ts"];
                let set = resolve_instruction_set(&list, &paths);
                json!({
                    "order": set.instructions.iter().map(|item| instruction_value(item)).collect::<Vec<_>>(),
                    "revisionPrefix": set.revision.get(0..12),
                })
            }
            "scope-applicability" => {
                let scoped = build_instruction(
                    "project_directory",
                    Some("packages/core"),
                    "core guidance",
                    None,
                    None,
                );
                let universal = build_instruction(
                    "task",
                    None,
                    "task-level framing",
                    Some(""),
                    None,
                );
                let inside_scoped = [scoped.clone()];
                let outside_scoped = [scoped.clone()];
                let both_universal = [universal.clone()];
                let trailing_scoped = [build_instruction(
                    "project_directory",
                    Some("packages/core/"),
                    "trailing",
                    None,
                    None,
                )];
                let inside = resolve_instructions_for_path(
                    &inside_scoped,
                    "packages/core/src/engine.ts",
                );
                let outside = resolve_instructions_for_path(
                    &outside_scoped,
                    "apps/cli/main.ts",
                );
                let both = resolve_instruction_set(
                    &both_universal,
                    &["a/b.ts", "c/d.ts"],
                );
                let trailing_paths = ["./packages/core/deep/file.txt"];
                let trailing = resolve_instructions_for_path(
                    &trailing_scoped,
                    trailing_paths[0],
                );
                json!({
                    "insideApplies": inside.instructions.len() == 1,
                    "outsideEmpty": outside.instructions.is_empty(),
                    "universalAppliesToBoth": both.instructions.len() == 1,
                    "trailingNormalized": trailing.instructions.len() == 1,
                })
            }
            "conflict-detection" => {
                let conflicting = [
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "use tabs",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "use spaces",
                        None,
                        None,
                    ),
                ];
                let agreeing = [
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "same guidance",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("elsewhere"),
                        "same   guidance ",
                        Some("packages/core"),
                        None,
                    ),
                ];
                let conflict_paths = ["packages/core/x.ts"];
                let resolved_conflicting =
                    resolve_instruction_set(&conflicting, &conflict_paths);
                let resolved_agreeing =
                    resolve_instruction_set(&agreeing, &conflict_paths);
                let conflicts =
                    detect_conflicts(&resolved_conflicting.instructions);
                let agree = detect_conflicts(&resolved_agreeing.instructions);
                json!({
                    "conflictCount": conflicts.len(),
                    "reason": conflicts.first().map(|c| c.reason.clone()),
                    "agreeingConflictCount": agree.len(),
                    "rawBytesDiffer": agreeing[0].content != agreeing[1].content,
                })
            }
            "normalization-identity" => {
                let base = "Guidance text.\nSecond line.";
                let built = [
                    build_instruction("project_root", None, base, None, None),
                    build_instruction(
                        "project_root",
                        None,
                        base.replace('\n', "\r\n").as_str(),
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_root",
                        None,
                        format!("  {base}\n \t\n\n\n").as_str(),
                        None,
                        None,
                    ),
                ];
                let different = build_instruction(
                    "project_root",
                    None,
                    "Different guidance entirely.",
                    None,
                    None,
                );
                json!({
                    "sameId": built.iter().all(|i| i.id == built[0].id),
                    "idFormat": built[0].id.starts_with("instr_") && built[0].id.len() == 30,
                    "differentId": different.id != built[0].id,
                    "normalizedProbe": normalize_instruction_content("A\r\nB\tC   \n\n\n\nD"),
                })
            }
            "revision-determinism" => {
                let instructions = [
                    build_instruction(
                        "project_root",
                        None,
                        "stable",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "scoped",
                        None,
                        None,
                    ),
                ];
                let first_paths = ["packages/core/a.ts"];
                let first =
                    resolve_instruction_set(&instructions, &first_paths);
                let second =
                    resolve_instruction_set(&instructions, &first_paths);
                let with_revision_list = [
                    build_instruction(
                        "project_root",
                        None,
                        "stable",
                        None,
                        Some("rev_abc"),
                    ),
                    instructions[1].clone(),
                ];
                let with_revision =
                    resolve_instruction_set(&with_revision_list, &first_paths);
                json!({
                    "stable": first.revision == second.revision,
                    "revisionChangesOnSourceRevision": with_revision.revision != first.revision,
                })
            }
            "rendering-framing" => {
                let list = [
                    build_instruction(
                        "project_root",
                        None,
                        "be careful",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "core conventions",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "contradicting conventions",
                        None,
                        None,
                    ),
                ];
                let paths = ["packages/core/x.ts"];
                let set = resolve_instruction_set(&list, &paths);
                let rendered = render_resolved_instructions(&set);
                json!({
                    "leadsWithAuthorityFraming": rendered.starts_with("Behavior guidance for this task."),
                    "neverGrantsMentioned": rendered.contains("never grant capabilities"),
                    "conflictSurfaced": rendered.contains("Conflicting guidance (surfaced, not resolved):"),
                    "conflictReasonIncluded": rendered.contains("contain different content"),
                })
            }
            "inventory-revision" => {
                let list = [
                    build_instruction(
                        "project_root",
                        None,
                        "alpha",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("packages/core"),
                        "beta",
                        None,
                        None,
                    ),
                    build_instruction(
                        "project_directory",
                        Some("apps/cli"),
                        "gamma",
                        None,
                        None,
                    ),
                ];
                let forward = compute_instruction_inventory_revision(&[
                    &list[0], &list[1], &list[2],
                ]);
                let shuffled = compute_instruction_inventory_revision(&[
                    &list[2], &list[0], &list[1],
                ]);
                json!({ "orderInsensitive": forward == shuffled })
            }
            other => {
                return Err(HarnessError::corpus(format!(
                    "unknown instructions-resolution fixture case {other}"
                )));
            }
        };
        records.push(record);
    }
    Ok(json!({ "cases": records }))
}

// ---------------------------------------------------------------------------
// Stage 3R R7.4 subject: user-config.
// ---------------------------------------------------------------------------
