//! Project alarm references must match an evaluable snapshot tag exactly.
//! Compilation supplies these names after selecting all scheduled instances.
//! Private FB fields, unused PROGRAMs and text values are never alarm inputs.

use std::collections::HashSet;

use crate::types::AlarmDef;

/// Reserved for runtime-generated device-health alarms, not project definitions.
pub const DEVICE_ALARM_PREFIX: &str = "__device/";

/// Reserved for the runtime's own "alarm evaluation is lost" alarm.
pub const SUPERVISION_ALARM_PREFIX: &str = "__supervision/";

/// The id of that alarm in the edge runtime's alarm list.
pub const SUPERVISION_ALARM_ID: &str = "__supervision/snapshot_tap";

/// One finding, keyed to its position in `alarms.toml` (0-based) so a caller
/// can cite the offending entry. Every finding is an error: an alarm that
/// cannot fire is not a style question.
#[derive(Debug, Clone, PartialEq)]
pub struct AlarmIssue {
    pub alarm_index: usize,
    pub id: String,
    pub message: String,
}

/// Each entry in `observable` is the exact case-sensitive name that a
/// snapshot will carry. The caller resolves duplicates across instances.
pub fn validate_alarms(alarms: &[AlarmDef], observable: &HashSet<String>) -> Vec<AlarmIssue> {
    check_definitions(alarms, Some(observable))
}

/// Validate edits before a project has enough source to bind alarm inputs.
pub fn validate_alarm_definitions(alarms: &[AlarmDef]) -> Vec<AlarmIssue> {
    check_definitions(alarms, None)
}

fn check_definitions(alarms: &[AlarmDef], observable: Option<&HashSet<String>>) -> Vec<AlarmIssue> {
    use crate::types::AlarmCondition;
    let mut issues = Vec::new();
    let mut seen_ids: HashSet<&str> = HashSet::new();
    for (index, def) in alarms.iter().enumerate() {
        if def.id.trim().is_empty() {
            issues.push(AlarmIssue {
                alarm_index: index,
                id: def.id.clone(),
                message: format!("alarm #{index} has an empty id"),
            });
        } else if !seen_ids.insert(def.id.as_str()) {
            issues.push(AlarmIssue {
                alarm_index: index,
                id: def.id.clone(),
                message: format!(
                    "duplicate alarm id '{}' — each alarm definition must have a unique id",
                    def.id
                ),
            });
        }
        if def.id.starts_with(DEVICE_ALARM_PREFIX) {
            issues.push(AlarmIssue {
                alarm_index: index,
                id: def.id.clone(),
                message: format!(
                    "alarm id '{}' uses the reserved device-health prefix '{DEVICE_ALARM_PREFIX}'",
                    def.id
                ),
            });
        }
        if def.id.starts_with(SUPERVISION_ALARM_PREFIX) {
            issues.push(AlarmIssue {
                alarm_index: index,
                id: def.id.clone(),
                message: format!(
                    "alarm id '{}' uses the reserved supervision prefix '{SUPERVISION_ALARM_PREFIX}'",
                    def.id
                ),
            });
        }
        if !def.deadband.is_finite() || def.deadband < crate::NumericValue::ZERO {
            issues.push(AlarmIssue {
                alarm_index: index,
                id: def.id.clone(),
                message: format!(
                    "alarm '{}' has invalid deadband ({}); must be finite and >= 0",
                    def.id, def.deadband
                ),
            });
        }
        let needs_limit = matches!(
            def.condition,
            AlarmCondition::Gt
                | AlarmCondition::Ge
                | AlarmCondition::Lt
                | AlarmCondition::Le
                | AlarmCondition::Eq
                | AlarmCondition::Ne
        );
        if needs_limit {
            match def.limit {
                Some(lim) if lim.is_finite() => {}
                Some(lim) => issues.push(AlarmIssue {
                    alarm_index: index,
                    id: def.id.clone(),
                    message: format!("alarm '{}' has non-finite limit ({lim})", def.id),
                }),
                None => issues.push(AlarmIssue {
                    alarm_index: index,
                    id: def.id.clone(),
                    message: format!(
                        "alarm '{}' uses a numeric condition without a limit",
                        def.id
                    ),
                }),
            }
        }
        if def.variable.trim().is_empty() {
            issues.push(AlarmIssue {
                alarm_index: index,
                id: def.id.clone(),
                message: format!("alarm '{}' has an empty variable name", def.id),
            });
            continue;
        }
        if observable.is_none_or(|tags| tags.contains(&def.variable)) {
            continue;
        }
        issues.push(AlarmIssue {
            alarm_index: index,
            id: def.id.clone(),
            message: format!(
                "alarm '{id}' watches '{var}', which is absent from the scheduled numeric and Boolean snapshot values. Check the exact spelling and instance prefix. This alarm can never fire",
                id = def.id,
                var = def.variable,
            ),
        });
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AlarmCondition, AlarmSeverity};

    fn alarm(id: &str, variable: &str) -> AlarmDef {
        AlarmDef {
            id: id.into(),
            variable: variable.into(),
            condition: AlarmCondition::IsTrue,
            limit: None,
            deadband: 0.0.into(),
            delay_ms: 0,
            severity: AlarmSeverity::default(),
            message: "m".into(),
        }
    }

    fn check(alarms: &[AlarmDef], tags: &[&str]) -> Vec<AlarmIssue> {
        validate_alarms(alarms, &tags.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn a_declared_bare_name_is_fine() {
        assert!(check(&[alarm("a", "level")], &["level", "tick"]).is_empty());
        assert!(check(&[], &["level"]).is_empty());
    }

    #[test]
    fn device_health_alarm_ids_are_reserved() {
        let issues = check(&[alarm("__device/bus0", "level")], &["level"]);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].message.contains("reserved"));
    }

    #[test]
    fn the_supervision_alarm_id_is_reserved() {
        for id in [SUPERVISION_ALARM_ID, "__supervision/anything"] {
            let issues = check(&[alarm(id, "level")], &["level"]);
            assert_eq!(issues.len(), 1, "{id}");
            assert!(
                issues[0].message.contains("reserved supervision prefix"),
                "{id}"
            );
        }
    }

    #[test]
    fn a_name_no_pou_declares_is_an_error_naming_the_alarm() {
        let issues = check(&[alarm("tank_hi", "levle")], &["level"]);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].alarm_index, 0);
        assert_eq!(issues[0].id, "tank_hi");
        assert!(issues[0].message.contains("'levle'"), "{:?}", issues[0]);
        assert!(
            issues[0].message.contains("can never fire"),
            "{:?}",
            issues[0]
        );
    }

    #[test]
    fn the_qualified_form_a_multi_program_snapshot_uses_is_accepted() {
        // Shared names arrive as `instance.name`; an alarm must say that, and
        // flagging it would be the false positive this linter must not make.
        assert!(check(
            &[alarm("a", "b_inst.level")],
            &["a_inst.level", "b_inst.level"]
        )
        .is_empty());
    }

    #[test]
    fn a_qualified_name_is_still_checked_on_both_halves() {
        // Unknown instance — nothing will ever produce that prefix.
        assert_eq!(
            check(&[alarm("a", "ghost.level")], &["main.level"]).len(),
            1
        );
        // Known instance, unknown variable.
        assert_eq!(check(&[alarm("a", "main.levle")], &["main.level"]).len(), 1);
    }

    #[test]
    fn case_matters_because_it_matters_to_the_engine() {
        // The compiler's debug map keeps the declared spelling and the engine
        // compares with `==`, so `Level` against a declared `level` really is
        // an alarm that never fires. Pinned end to end by
        // `runtime::tests::snapshot_names_match_the_declared_spelling`.
        assert_eq!(check(&[alarm("a", "Level")], &["level"]).len(), 1);
        assert!(check(&[alarm("a", "Level_SP")], &["Level_SP"]).is_empty());
    }

    #[test]
    fn every_bad_definition_is_reported_not_just_the_first() {
        let issues = check(
            &[
                alarm("a", "nope"),
                alarm("b", "level"),
                alarm("c", "also_nope"),
            ],
            &["level"],
        );
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0].alarm_index, 0);
        assert_eq!(
            issues[1].alarm_index, 2,
            "index must point at the real entry"
        );
    }
}
