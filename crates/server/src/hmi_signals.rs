//! Both inspection and generation start with the same PROGRAM instances.
//! A private variable of a FUNCTION or an FB cannot satisfy an HMI
//! binding. A repeated PROGRAM must contribute once per instance.
use crate::error::ApiError;
use ia2_engine::VariableInfo;
use project::ProjectStore;
use std::collections::HashMap;

pub(super) fn visit_programs(
    store: &ProjectStore,
    mut visit: impl FnMut(&str, &str, Option<&str>, &[VariableInfo]),
) -> Result<(), ApiError> {
    let tasks = store.read_tasks()?.unwrap_or_default();
    let mut schedule: HashMap<String, Vec<&str>> = HashMap::new();
    for pi in &tasks.programs {
        schedule
            .entry(pi.program.to_ascii_lowercase())
            .or_default()
            .push(&pi.instance);
    }
    let mut total = 0usize;
    for pou in store.read_pous()? {
        if project::is_library_slug(&pou.path) {
            continue;
        }
        for group in ia2_engine::extract_symbol_groups(&pou.source, pou.language) {
            let Some(name) = group.program else { continue };
            let vars = group.variables;
            // Before scheduling a program it can run under its own name.
            let draft = [name.as_str()];
            let instances = schedule
                .get(&name.to_ascii_lowercase())
                .map(Vec::as_slice)
                .unwrap_or(&draft);
            total = total.saturating_add(vars.len().saturating_mul(instances.len()));
            if total > ia2_engine::MAX_PUBLIC_SYMBOLS || instances.len() > ia2_engine::MAX_INSTANCES
            {
                return Err(ApiError::Unprocessable(
                    "HMI symbol index exceeds the project limit".into(),
                ));
            }
            let alias = (instances.len() == 1).then_some(name.as_str());
            for instance in instances {
                visit(&pou.path, instance, alias, &vars);
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Directions {
    pub declarations: usize,
    pub inputs: usize,
}

pub(crate) type Variables = HashMap<String, Directions>;

pub(crate) fn project_variable_directions(store: &ProjectStore) -> Result<Variables, ApiError> {
    let mut index = Variables::new();
    visit_programs(store, |_, instance, _, vars| {
        for v in vars {
            if v.direction == "fb_instance" {
                continue;
            }
            for key in [
                v.name.to_ascii_lowercase(),
                project::qualified_tag_key(instance, &v.name),
            ] {
                let entry = index.entry(key).or_default();
                entry.declarations += 1;
                entry.inputs += usize::from(v.direction == "input");
            }
        }
    })?;
    Ok(index)
}
