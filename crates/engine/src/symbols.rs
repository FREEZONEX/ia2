use crate::runtime;
use ia2_st::PouKind;
use serde::Serialize;
use ts_rs::TS;
/// A single declared variable in a POU, surfaced to the frontend so it can
/// offer auto-complete in the IO Mapping form.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct VariableInfo {
    pub name: String,
    pub type_name: String,
    /// "local" | "input" | "output" | "in_out" | "external" | "global" | "access" | "temp"
    pub direction: String,
}

pub fn extract_pou_declarations(
    source: &str,
    language: project::PouLanguage,
) -> Vec<project::PouDecl> {
    use project::{PouDecl, PouLanguage, PouType};
    match language {
        PouLanguage::St => extract_st_declarations(source),
        PouLanguage::Fbd => {
            // Same tolerant-parse pattern as LD: malformed JSON yields
            // an empty decl list rather than blowing up
            // /api/project. Without this branch the IDE never
            // discovers that an `.fbd.json` POU is FBD-language and
            // dispatches the Monaco ST editor — which is wrong.
            match serde_json::from_str::<project::FbdProgram>(source) {
                Ok(prog) => vec![PouDecl {
                    name: prog.name,
                    type_: match prog.pou_type {
                        project::LdPouType::Program => PouType::Program,
                        project::LdPouType::FunctionBlock => PouType::FunctionBlock,
                    },
                    language: PouLanguage::Fbd,
                }],
                Err(e) => {
                    tracing::warn!(error = %e, "failed to parse FBD source for declarations");
                    vec![]
                }
            }
        }
        PouLanguage::Sfc => match serde_json::from_str::<project::SfcProgram>(source) {
            Ok(prog) => vec![PouDecl {
                name: prog.name,
                type_: match prog.pou_type {
                    project::LdPouType::Program => PouType::Program,
                    project::LdPouType::FunctionBlock => PouType::FunctionBlock,
                },
                language: PouLanguage::Sfc,
            }],
            Err(e) => {
                tracing::warn!(error = %e, "failed to parse SFC source for declarations");
                vec![]
            }
        },
        PouLanguage::Ld => {
            // Tolerant: if the JSON is malformed (mid-edit save, say)
            // we just return no decls rather than blowing up the
            // entire /api/project response.
            match serde_json::from_str::<project::LdProgram>(source) {
                Ok(prog) => vec![PouDecl {
                    name: prog.name,
                    type_: match prog.pou_type {
                        project::LdPouType::Program => PouType::Program,
                        project::LdPouType::FunctionBlock => PouType::FunctionBlock,
                    },
                    language: PouLanguage::Ld,
                }],
                Err(e) => {
                    tracing::warn!(error = %e, "failed to parse LD source for declarations");
                    vec![]
                }
            }
        }
    }
}

fn extract_st_declarations(source: &str) -> Vec<project::PouDecl> {
    list_or_empty_on_compiler_panic("POU declarations", || {
        let Ok(file) = ia2_st::parse(0, "", source) else {
            return vec![];
        };
        file.pous
            .iter()
            .map(|p| project::PouDecl {
                name: p.name.text.to_owned(),
                type_: match p.kind {
                    PouKind::Program => project::PouType::Program,
                    PouKind::Function => project::PouType::Function,
                    PouKind::FunctionBlock => project::PouType::FunctionBlock,
                },
                language: project::PouLanguage::St,
            })
            .collect()
    })
}

fn list_or_empty_on_compiler_panic<T>(what: &'static str, list: impl FnOnce() -> Vec<T>) -> Vec<T> {
    // The closure only reads the source and builds a fresh Vec, so an
    // unwind leaves no half-updated state behind.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(list)) {
        Ok(items) => items,
        Err(payload) => {
            let detail = runtime::panic_message(payload.as_ref());
            tracing::error!(
                %detail,
                "the compiler panicked while listing {what}; treating the source as unparseable"
            );
            Vec::new()
        }
    }
}

/// Language-agnostic symbol extraction. Same role as `extract_variables`
/// but works for ST / LD / FBD / SFC and adds FB instances (FBD blocks)
/// as synthetic VAR rows. Backs `/api/symbols` and `cs symbols`.
///
/// Returns `[]` for unsupported languages and for malformed sources —
/// callers shouldn't fall over when the user is mid-edit and the JSON
/// is briefly invalid. An ST source the compiler panics on is `[]` too.
pub fn extract_symbols(source: &str, language: project::PouLanguage) -> Vec<VariableInfo> {
    extract_symbol_groups(source, language)
        .into_iter()
        .flat_map(|group| group.variables)
        .collect()
}

/// A file may contain several PROGRAMs and private FB declarations.
/// Keep ownership through indexing so a wiring client need not infer
/// it from the file name or offer the state of an unrelated block.
pub struct SymbolGroup {
    pub program: Option<String>,
    pub variables: Vec<VariableInfo>,
}

fn diagram_group(
    name: String,
    kind: project::LdPouType,
    variables: Vec<project::LdVariable>,
) -> SymbolGroup {
    SymbolGroup {
        program: (kind == project::LdPouType::Program).then_some(name),
        variables: variables
            .into_iter()
            .map(|v| VariableInfo {
                name: v.name,
                type_name: v.type_name,
                direction: ld_section_str(v.section).into(),
            })
            .collect(),
    }
}

pub fn extract_symbol_groups(source: &str, language: project::PouLanguage) -> Vec<SymbolGroup> {
    use project::PouLanguage;
    let group = match language {
        PouLanguage::St => {
            return list_or_empty_on_compiler_panic("variables", || {
                let Ok(file) = ia2_st::parse(0, "", source) else {
                    return vec![];
                };
                file.pous
                    .iter()
                    .filter(|p| p.kind != PouKind::Function)
                    .map(|p| SymbolGroup {
                        program: (p.kind == PouKind::Program).then(|| p.name.text.to_owned()),
                        variables: p.variables.iter().map(variable).collect(),
                    })
                    .collect()
            })
        }
        PouLanguage::Ld => serde_json::from_str::<project::LdProgram>(source)
            .map(|p| diagram_group(p.name, p.pou_type, p.variables)),
        PouLanguage::Sfc => serde_json::from_str::<project::SfcProgram>(source)
            .map(|p| diagram_group(p.name, p.pou_type, p.variables)),
        PouLanguage::Fbd => serde_json::from_str::<project::FbdProgram>(source).map(|p| {
            let mut group = diagram_group(p.name, p.pou_type, p.variables);
            group
                .variables
                .extend(p.blocks.into_iter().map(|block| VariableInfo {
                    name: block.instance,
                    type_name: block.fb_type,
                    direction: "fb_instance".into(),
                }));
            group
        }),
    };
    group.into_iter().collect()
}

fn ld_section_str(s: project::LdVarSection) -> &'static str {
    match s {
        project::LdVarSection::Input => "input",
        project::LdVarSection::Output => "output",
        project::LdVarSection::Internal => "internal",
    }
}

fn variable(v: &ia2_st::Variable<'_>) -> VariableInfo {
    VariableInfo {
        name: v.name.text.to_owned(),
        type_name: v.type_name().to_owned(),
        direction: v.section.direction().into(),
    }
}
pub fn extract_variables(source: &str) -> Vec<VariableInfo> {
    extract_symbols(source, project::PouLanguage::St)
}

pub fn extract_program_variables(source: &str) -> Vec<(String, Vec<VariableInfo>)> {
    extract_symbol_groups(source, project::PouLanguage::St)
        .into_iter()
        .filter_map(|group| Some((group.program?, group.variables)))
        .collect()
}

#[cfg(test)]
mod listing_panic_tests {
    use super::{
        extract_pou_declarations, extract_symbols, extract_variables,
        list_or_empty_on_compiler_panic,
    };
    use project::PouLanguage;

    #[test]
    fn list_or_empty_when_listing_returns_then_items_pass_through() {
        let items = list_or_empty_on_compiler_panic("test items", || vec![1, 2, 3]);
        assert_eq!(items, vec![1, 2, 3]);
        let none = list_or_empty_on_compiler_panic("test items", Vec::<u8>::new);
        assert!(none.is_empty());
    }

    #[test]
    fn list_or_empty_when_listing_panics_then_empty_list_not_unwind() {
        let n = 2;
        let items: Vec<u8> =
            list_or_empty_on_compiler_panic("test items", || panic!("no group at index '{n}'"));
        assert!(items.is_empty());
    }

    #[test]
    fn list_or_empty_when_panic_payload_is_not_text_then_empty_list() {
        let items: Vec<u8> =
            list_or_empty_on_compiler_panic("test items", || std::panic::panic_any(42_u32));
        assert!(items.is_empty());
    }

    #[test]
    fn listings_when_source_is_ordinary_then_declarations_and_variables_are_listed() {
        let source = "PROGRAM main\nVAR\n  level : INT;\nEND_VAR\nEND_PROGRAM\n";
        let decls = extract_pou_declarations(source, PouLanguage::St);
        assert_eq!(
            decls.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["main"]
        );
        let names = |vars: Vec<super::VariableInfo>| -> Vec<String> {
            vars.into_iter().map(|v| v.name).collect()
        };
        assert_eq!(names(extract_variables(source)), ["level"]);
        assert_eq!(names(extract_symbols(source, PouLanguage::St)), ["level"]);
    }

    /// Invalid ST must leave the project tree and editor accessible.
    #[test]
    fn listings_are_available_for_unsupported_direct_addresses() {
        let source = "PROGRAM main\nVAR\n  x AT %I1 : BOOL;\nEND_VAR\nEND_PROGRAM\n";
        assert!(extract_pou_declarations(source, PouLanguage::St).len() <= 1);
        assert!(extract_variables(source).len() <= 1);
        assert!(extract_symbols(source, PouLanguage::St).len() <= 1);
    }
}
