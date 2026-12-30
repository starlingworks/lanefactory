//! Texts shipped with `lanefactory` (contract section 10, M1.3): the shared rules, which
//! open every generated definition body (contract section 2), and the built-in role texts,
//! which reach the model through the `brief` tool. All are constants embedded in the
//! binary; nothing in them varies by build, step or attempt, so the definition body stays
//! a shared request prefix.

/// The shared rules: the first part of every definition body (shared rules, primer, file
/// map; the definition snapshot of section 2 hashes these bytes).
pub const SHARED_RULES: &str = include_str!("texts/shared-rules.md");

/// The `implement` role text (the brief's `# Role` for a `change` block).
pub const ROLE_IMPLEMENT: &str = include_str!("texts/role-implement.md");

/// The `design` role text (the brief's `# Role` for a design step, M2 contract section 5).
pub const ROLE_DESIGN: &str = include_str!("texts/role-design.md");

/// The `author` role text (the brief's `# Role` for an `author` call of a lane script).
pub const ROLE_AUTHOR: &str = include_str!("texts/role-author.md");

/// The `review` role text (the brief's `# Role` for a review step, M2 contract section 5).
pub const ROLE_REVIEW: &str = include_str!("texts/role-review.md");

/// The `review` role text of a build whose changes are reviewed before the full tests run on them
/// (D92): [`ROLE_REVIEW`] but for what it says of the tests.
pub const ROLE_REVIEW_FIRST: &str = include_str!("texts/role-review-first.md");

/// [`role_text`] of a build that has a change reviewed before its full tests, if `review_first`.
pub fn role_text_in(role: &str, review_first: bool) -> Option<&'static str> {
    if review_first && role == "review" { Some(ROLE_REVIEW_FIRST) } else { role_text(role) }
}

/// The built-in role text of a role id: one for the role of every block that runs as a
/// session.
pub fn role_text(role: &str) -> Option<&'static str> {
    match role {
        "implement" => Some(ROLE_IMPLEMENT),
        "design" => Some(ROLE_DESIGN),
        "author" => Some(ROLE_AUTHOR),
        "review" => Some(ROLE_REVIEW),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chooser::CallArgs;
    use crate::rules::Ruled;
    use crate::work::RunsAs;

    #[test]
    fn texts_are_constant_and_name_the_tools() {
        assert!(SHARED_RULES.contains("`brief`") && SHARED_RULES.contains("`result`"));
        assert_eq!(role_text("implement"), Some(ROLE_IMPLEMENT));
        assert_eq!(role_text("design"), Some(ROLE_DESIGN));
        assert_eq!(role_text("review"), Some(ROLE_REVIEW));
        assert_eq!(role_text("author"), Some(ROLE_AUTHOR));
        assert_eq!(role_text("record"), None);
        // Every call of a script that runs as a session has a role with a text.
        let mut fold = crate::testutil::set_up(crate::testutil::created("b"));
        fold.head = Some(crate::event::Snapshot::of_only_repo("c1"));
        let role = |op: &str| {
            let args = if op == "run" { serde_json::json!({"argv": ["true"]}) } else { serde_json::json!({}) };
            let Ruled::Call(call) = crate::testutil::ruled(&fold, op, op, args, &[]) else { panic!("{op}") };
            let role = CallArgs::of(&call.args).unwrap().role;
            assert_eq!(role.is_some(), call.runs_as == RunsAs::Session, "{op}");
            role
        };
        let roles: Vec<String> = ["design", "author", "change", "check", "review", "run"].into_iter().filter_map(role).collect();
        assert_eq!(roles, ["design", "author", "implement", "review"]);
        assert!(roles.iter().all(|r| role_text(r).is_some()));
        for t in [SHARED_RULES, ROLE_IMPLEMENT, ROLE_DESIGN, ROLE_AUTHOR, ROLE_REVIEW, ROLE_REVIEW_FIRST] {
            assert!(t.ends_with('\n') && !t.contains('\r'));
            // Nothing per build or step: no placeholders or step variables.
            assert!(!t.contains("{{") && !t.contains("LANEFACTORY_"));
        }
    }

    #[test]
    fn role_texts_carry_the_m2_wording() {
        // M2 contract section 5: the implementer follows the design and answers review
        // findings; the designer writes the draft the lint checks.
        for rule in [
            "An Acceptance item you cannot meet is `blocked`, not a silent change.",
            "On a repair after a review, fix every blocking finding or say in the summary why it is wrong.",
        ] {
            assert!(ROLE_IMPLEMENT.contains(rule), "{rule}");
        }
        assert!(ROLE_DESIGN.contains(crate::design::DRAFT_PATH));
        for h in crate::design::HEADINGS {
            assert!(ROLE_DESIGN.contains(&format!("`{h}`")), "{h}");
        }
        assert!(ROLE_DESIGN.contains("12,000 bytes") && ROLE_DESIGN.contains("At most 40 lines"));
        // The review role: what is blocking, no rerun of the suite, no lasting change.
        for rule in [
            // One wording for both lanes, and generated files are blocking.
            "against the goal and, when the brief has a design section, the design note's Acceptance list",
            "do not run it again",
            "Leave no trace: no edits, no new files, no commits",
            "At most 8 blocking findings",
        ] {
            assert!(ROLE_REVIEW.contains(rule), "{rule}");
        }
        // D93: a defect blocks when real use can reach it; the same rule in both review roles.
        for role in [ROLE_REVIEW, ROLE_REVIEW_FIRST] {
            for rule in [
                "an Acceptance item or a requirement of the goal that is not met in a case the goal is about;",
                "a wrong result, lost work or lost data in a case that occurs in normal use, or in a rare case that real use can reach, however rare, when the failure stays silent or cannot be undone;",
                "something let through that must be refused;",
                "a broken interface that others use, or a change outside the goal that alters behaviour;",
                "a test deleted, skipped or weakened;",
                "a committed file that is a cache, build output or other generated artefact the goal does not ask for (name the path);",
                "wording that would lead someone to a wrong or harmful action.",
                "says how real use reaches the case: who does what, or which events happen in which order.",
                "Everything else is `minor`, and still reported: a case real use cannot reach",
                "an unlikely case that fails at once with a clear error;",
                "wording that misleads nobody;",
            ] {
                assert!(role.contains(rule), "{rule}");
            }
            assert!(!role.contains("concrete failing input"));
        }
    }

    /// D92: the two review roles differ in what they say of the tests, and in nothing else.
    #[test]
    fn the_role_of_a_review_before_the_tests_differs_in_one_line() {
        assert_eq!((role_text_in("review", true), role_text_in("review", false)), (Some(ROLE_REVIEW_FIRST), Some(ROLE_REVIEW)));
        for role in ["implement", "design", "author", "record"] {
            assert_eq!(role_text_in(role, true), role_text(role), "{role}");
        }
        let differ: Vec<_> = ROLE_REVIEW.lines().zip(ROLE_REVIEW_FIRST.lines()).filter(|(a, b)| a != b).collect();
        assert_eq!((differ.len(), ROLE_REVIEW.lines().count()), (1, ROLE_REVIEW_FIRST.lines().count()));
        let line = differ[0].1;
        assert!(!line.contains("already passed"), "{line}");
        for rule in ["only after a review that accepts", "do not run it", "A missing test run is not a finding", "You may run a single test"] {
            assert!(line.contains(rule), "{rule}: {line}");
        }
    }

    #[test]
    fn shared_rules_carry_the_m1_4_wording() {
        // The shell-call limit, batched reads, no re-reading of the brief.
        for rule in [
            "No single shell call longer than about 3 minutes. No sleep, until or tail loops over background output; split long work into shorter calls. Do not start background processes that outlive your command.",
            "Batch reads: one message, one Read call per file.",
            "Brief sections not marked [partial] are complete: do not re-read the brief or the files they come from.",
        ] {
            assert!(SHARED_RULES.contains(rule), "{rule}");
        }
        assert!(SHARED_RULES.contains(crate::brief::PARTIAL.trim()), "the label the brief uses");
    }
}
