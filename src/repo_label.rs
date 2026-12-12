//! The `repo:<owner>/<name>` label: which repository a seed's work lands in.
//!
//! A seed has no repository field. Until a first-class subject is decided,
//! the repository is a label of one checked form. A malformed `repo:` label is
//! refused here and by `seeds:SeedShape` (`shapes/seeds.shapes.ttl`); a work
//! seed without one gets one advisory line from `sd create`, never a refusal.

use crate::error::{Result, SdError};

/// Every repository label starts with this.
pub const PREFIX: &str = "repo:";

/// The seed types whose work lands in a repository, so `sd create` advises
/// when one is filed without a `repo:` label.
pub const ADVISED_TYPES: &[&str] = &["task", "bug", "feature"];

fn owner_ok(owner: &str) -> bool {
    owner
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn name_ok(name: &str) -> bool {
    name.chars().any(|c| c != '.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `label` is a well-formed `repo:<owner>/<name>`. The same form as
/// the `schema:keywords` pattern in the seeds shapes.
pub fn is_well_formed(label: &str) -> bool {
    label
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(owner, name)| owner_ok(owner) && name_ok(name))
}

/// Refuse a `repo:` label that is not `repo:<owner>/<name>`. Any other label
/// passes.
pub fn refuse_malformed(label: &str) -> Result<()> {
    if label.starts_with(PREFIX) && !is_well_formed(label) {
        return Err(SdError::refused(format!(
            "{label}: a repo label is repo:<owner>/<name>, for example repo:scbrown/seeds \
             (owner: letters, digits and '-'; name: letters, digits, '.', '_' and '-')"
        )));
    }
    Ok(())
}

/// The advisory line for a new seed of a work type that names no repository,
/// or `None`. Advisory only: the seed is written either way.
pub fn advisory<'a>(
    id: &str,
    issue_type: &str,
    labels: impl IntoIterator<Item = &'a String>,
) -> Option<String> {
    let mut labels = labels.into_iter();
    (ADVISED_TYPES.contains(&issue_type) && !labels.any(|l| l.starts_with(PREFIX))).then(|| {
        format!(
            "advisory: {id} names no repository; add one with `sd label add {id} repo:<owner>/<name>`"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_is_owner_slash_name() {
        for ok in [
            "repo:scbrown/seeds",
            "repo:intigraph/tambo",
            "repo:a-b/c.d_e-f",
            "repo:x/.github",
        ] {
            assert!(is_well_formed(ok), "{ok}");
            assert!(refuse_malformed(ok).is_ok(), "{ok}");
        }
        for bad in [
            "repo:",
            "repo:seeds",
            "repo:/seeds",
            "repo:scbrown/",
            "repo:scbrown/seeds/x",
            "repo:-x/y",
            "repo:sc brown/seeds",
            "repo:scbrown/..",
            "repo:scbrown/se:eds",
        ] {
            assert!(!is_well_formed(bad), "{bad}");
            assert!(refuse_malformed(bad).is_err(), "{bad}");
        }
        // Not a repo label at all: untouched.
        for other in ["infra", "Repo:x", "repository", "reposition:x"] {
            assert!(refuse_malformed(other).is_ok(), "{other}");
        }
    }

    #[test]
    fn only_work_types_without_a_repo_label_are_advised() {
        let none: Vec<String> = vec![];
        let with = vec!["infra".to_string(), "repo:scbrown/seeds".to_string()];
        assert!(advisory("s1", "task", &none).is_some());
        assert!(advisory("s1", "bug", &none).is_some());
        assert!(advisory("s1", "feature", &none).is_some());
        assert!(advisory("s1", "task", &with).is_none());
        assert!(advisory("s1", "epic", &none).is_none());
        assert!(advisory("s1", "ask", &none).is_none());
    }
}
