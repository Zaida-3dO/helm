//! The addendum sections Helm registers itself.
//!
//! - `replies` (order 10): how to write to the user, said once: how long a reply should be (the
//!   chat's own level, else its profile's choice for new chats, else the install-wide
//!   `responseVerbosity`; low by default, and high says nothing about length), then what holds at
//!   every level: the work already shows, so no narration, and progress is a tool call, not prose.
//! - `links` (order 20): the link teaching (vault notes and `file:line`, the panel crate's
//!   fragment), adopted unchanged through [`AdoptedSection`] so it is taught once.

use crate::addendum::AddendumSection;
use helm_core::db::Database;
use helm_workers::contrib::{LaunchContributor, LaunchCtx};
use serde_json::Value;
use std::sync::Arc;

pub const VERBOSITY_LOW: &str = "Lead with the result in one or two sentences; a short list only when it helps; more only when asked.";
pub const VERBOSITY_MEDIUM: &str =
    "Be reasonably concise: lead with the result, then the detail that matters.";

/// What holds at every reply length. It rides every launch, on Claude and on a local model alike.
pub const REPLIES: &str = "Leave out preamble, recaps and what your tools did: the user already sees your steps. While you work, `app_progress` shows one live line; it may never be seen, so the final reply must stand on its own.";

/// The reply length a chat follows when it has none of its own: the one its profile chose for new
/// chats (the profile acting now, for a chat with no owner), else the install-wide one, `low`
/// when unset or unknown.
pub fn verbosity(db: &Database, chat_id: &str) -> String {
    let valid = |v: &Value| match v {
        Value::String(s) if matches!(s.as_str(), "low" | "medium" | "high") => Some(s.clone()),
        _ => None,
    };
    db.snapshot(|tx| {
        let owner = tx
            .query_row(
                "SELECT NULLIF(profile_id, '') FROM chats WHERE id = ?1",
                [chat_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
            .or_else(|| helm_core::prefs::acting_profile(tx));
        Ok::<_, rusqlite::Error>(
            helm_core::prefs::profile_default(tx, owner.as_deref(), "responseVerbosity")
                .as_ref()
                .and_then(valid)
                .or_else(|| {
                    helm_core::prefs::read(tx, "responseVerbosity")
                        .as_ref()
                        .and_then(valid)
                }),
        )
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| "low".into())
}

pub struct RepliesSection {
    pub db: Arc<Database>,
}

impl AddendumSection for RepliesSection {
    fn id(&self) -> &'static str {
        "replies"
    }
    fn order(&self) -> i32 {
        10
    }
    fn text(&self, ctx: &LaunchCtx<'_>) -> Option<String> {
        // The chat's own level when it has one, else the new-chat default.
        let length = match crate::chat_verbosity::level_for(&self.db, ctx.chat_id).as_str() {
            "low" => format!("{VERBOSITY_LOW} "),
            "medium" => format!("{VERBOSITY_MEDIUM} "),
            _ => String::new(),
        };
        Some(format!("Replies: {length}{REPLIES}"))
    }
}

/// An existing fragment contributor adopted as a section: its system-prompt text, nothing else.
pub struct AdoptedSection {
    pub id: &'static str,
    pub order: i32,
    pub inner: Arc<dyn LaunchContributor>,
}

impl AddendumSection for AdoptedSection {
    fn id(&self) -> &'static str {
        self.id
    }
    fn order(&self) -> i32 {
        self.order
    }
    fn text(&self, ctx: &LaunchCtx<'_>) -> Option<String> {
        let parts = self.inner.contribute(ctx).system_prompt;
        let t = parts.join("\n\n");
        (!t.trim().is_empty()).then_some(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addendum::Addendum;
    use helm_core::db::MigrationRegistry;
    use helm_workers::contrib::LaunchExtras;

    struct Frag;
    impl LaunchContributor for Frag {
        fn contribute(&self, _: &LaunchCtx<'_>) -> LaunchExtras {
            LaunchExtras {
                system_prompt: vec!["Links open in Helm's side panel.".into()],
                ..Default::default()
            }
        }
    }

    #[test]
    fn replies_are_short_by_default_and_high_says_nothing_about_length() {
        let dir = tempfile::tempdir().unwrap();
        let db =
            Arc::new(Database::open(&dir.path().join("t.db"), &MigrationRegistry::new()).unwrap());
        let mut a = Addendum::new();
        a.register_section(Arc::new(RepliesSection { db: db.clone() }))
            .register_section(Arc::new(AdoptedSection {
                id: "links",
                order: 20,
                inner: Arc::new(Frag),
            }));
        let ctx = LaunchCtx {
            chat_id: "c",
            cwd: "C:/w",
        };
        let low = a.compose(&ctx).unwrap();
        assert!(low.contains(VERBOSITY_LOW), "low is the default");
        assert!(
            low.ends_with("Links open in Helm's side panel."),
            "the link teaching is adopted once"
        );
        assert_eq!(low.matches("side panel").count(), 1);
        let set = |v: &str| {
            db.write(|tx| {
                helm_core::prefs::set_raw(tx, "responseVerbosity", &serde_json::json!(v))
                    .map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .unwrap()
        };
        set("medium");
        assert!(a.compose(&ctx).unwrap().contains(VERBOSITY_MEDIUM));
        set("high");
        assert_eq!(
            a.compose(&ctx).unwrap(),
            format!("Replies: {REPLIES}\n\nLinks open in Helm's side panel.")
        );
        set("bogus");
        assert!(a.compose(&ctx).unwrap().contains(VERBOSITY_LOW));
    }
}
