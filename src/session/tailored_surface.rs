//! Account-scoped resources permitted in Tailored Session profiles.

/// Pi packages that only append to the system prompt: no tools, commands or
/// actions. Ledger adds the house writing voice to every Pi profile through
/// `bundle-writing-style-pi`, Tailored profiles included (CRA-1995).
pub(crate) fn is_prompt_only_resource(key: &str) -> bool {
    key == "pi-package/house-writing-style"
}

/// A model-only Tailored lock: at least one model, plus prompt-only packages.
pub(crate) fn is_model_only<'a>(mut keys: impl Iterator<Item = &'a str>) -> bool {
    let mut has_model = false;
    let only = keys.all(|key| {
        let model = key.starts_with("models/") && key.len() > 7;
        has_model |= model;
        model || is_prompt_only_resource(key)
    });
    only && has_model
}

pub(crate) fn allows_capture_resource(key: &str, work: bool) -> bool {
    if is_prompt_only_resource(key) {
        return true;
    }
    match key {
        "skill/capture-idea"
        | "skill/linear-project-work"
        | "skill/librarian"
        | "skill/artifacts"
        | "pi-package/pi-mcp-adapter" => true,
        "skill/jira" | "skill/confluence" => work,
        _ => key.starts_with("models/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_resources_are_scoped_without_allowing_daily_bundles() {
        for (resource, personal, work) in [
            ("skill/capture-idea", true, true),
            ("skill/linear-project-work", true, true),
            ("skill/librarian", true, true),
            ("skill/artifacts", true, true),
            ("skill/jira", false, true),
            ("skill/confluence", false, true),
            ("models/capture", true, true),
            ("pi-package/pi-mcp-adapter", true, true),
            ("pi-package/house-writing-style", true, true),
            ("skill/worktree", false, false),
            ("skill/confluence-extra", false, false),
            ("pi-package/pi-subagents", false, false),
            ("settings/daily", false, false),
        ] {
            assert_eq!(
                allows_capture_resource(resource, false),
                personal,
                "{resource}"
            );
            assert_eq!(allows_capture_resource(resource, true), work, "{resource}");
        }
    }

    #[test]
    fn model_only_locks_need_a_model_and_admit_only_prompt_only_packages() {
        for (keys, ok) in [
            (&["models/work"][..], true),
            (&["pi-package/house-writing-style", "models/work"][..], true),
            (&["pi-package/house-writing-style"][..], false),
            (&[][..], false),
            (&["models/"][..], false),
            (
                &["models/work", "pi-package/pi-better-render-0-5-0"][..],
                false,
            ),
            (&["models/work", "skill/capture-idea"][..], false),
        ] {
            assert_eq!(is_model_only(keys.iter().copied()), ok, "{keys:?}");
        }
    }
}
