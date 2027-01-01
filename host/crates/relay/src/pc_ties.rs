//! The chats that belong to this PC because the hub sends their messages here: a Telegram group's,
//! and each person's Telegram, voice and speaker chats. They do not move to another PC, where the
//! next message would not find them. A group's chat and a speaker's also keep their folder: what they
//! may do hangs on that ([`crate::tg_groups`], [`crate::lean`]).

use helm_chats::moving::PcTies;
use helm_core::db::Database;
use std::path::PathBuf;
use std::sync::Arc;

pub struct ChannelTies {
    pub db: Arc<Database>,
    pub profile_dir: PathBuf,
}

impl ChannelTies {
    fn is_groups(&self, chat_id: &str) -> bool {
        crate::tg_groups::in_group_area(&self.db, &self.profile_dir, chat_id)
    }
}

impl PcTies for ChannelTies {
    fn stays(&self, chats: &[String]) -> Option<String> {
        if chats.iter().any(|c| self.is_groups(c)) {
            return Some(
                "This is a Telegram group's chat and stays on the PC that takes the group's messages."
                    .to_owned(),
            );
        }
        let dir = &self.profile_dir;
        let profiles = self
            .db
            .snapshot(|tx| helm_profiles::store::list(tx))
            .unwrap_or_default();
        for p in &profiles {
            let tag = crate::telegram::load_tag(&crate::people::telegram_paths(dir, &p.id).tag);
            if tag.is_some_and(|t| chats.contains(&t.chat_id)) {
                return Some(
                    "This is the chat that answers Telegram and stays on the PC that takes the messages. Start a new one in Settings > Hub, then move this one."
                        .to_owned(),
                );
            }
            if chats
                .iter()
                .any(|c| crate::people::voice_chat_here(dir, &p.id, c))
            {
                return Some(
                    "This is a voice chat, on the phone or a speaker, and stays on the PC that answers it. Start a new one in Settings > Hub, then move this one."
                        .to_owned(),
                );
            }
        }
        None
    }

    fn own_folder(&self, cwd: &str) -> bool {
        let dir = &self.profile_dir;
        let under = |d: PathBuf| helm_chats::follow::below(&d, cwd);
        under(crate::voice::folder(dir)).is_some()
            || under(crate::channel::speaker_folder(dir)).is_some()
            || crate::tg_groups::below_area(dir, cwd).is_some()
            || under(dir.join("telegram")).is_some_and(|p| p.iter().any(|s| s == "service-repair"))
    }

    fn keeps_folder(&self, chat_id: &str) -> Option<String> {
        let whose = if self.is_groups(chat_id) {
            "This is a Telegram group's chat and works only in the group's own folder."
        } else if crate::lean::is_speaker_chat(&self.db, &self.profile_dir, chat_id) {
            "This is a room speaker's chat and works only in the speakers' own folder."
        } else {
            return None;
        };
        Some(format!("{whose} Start a new chat to work in another one."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_chats::moving::Ties;
    use helm_core::db::MigrationRegistry;
    use helm_ipc::{Dispatcher, OpCtx, OpRegistry, RecordingSink, Services};
    use serde_json::json;

    #[test]
    fn a_channels_chat_stays_and_a_groups_chat_keeps_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = MigrationRegistry::new();
        helm_chats::register_migrations(&mut reg);
        helm_profiles::register_migrations(&mut reg);
        let db = Arc::new(Database::open(&dir.path().join("t.sqlite3"), &reg).unwrap());
        let make = |cwd: &str| {
            db.write(|tx| helm_chats::store::create_chat(tx, cwd, None, None, 1))
                .unwrap()
        };
        let pid = db
            .snapshot(|tx| helm_profiles::store::home(tx))
            .unwrap()
            .unwrap()
            .id;
        let group = make(&crate::tg_groups::folder(dir.path(), &pid, "-100200").to_string_lossy());
        let spoken = make(
            &crate::channel::speaker_folder(dir.path())
                .join(&pid)
                .to_string_lossy(),
        );
        let [telegram, voice, talk, kept, plain] = [(); 5].map(|()| make("C:/work/other"));
        let tag = |chat: &str| json!({"chatId": chat, "startedAt": 1, "lastTurnAt": 1, "tokensAtStart": 0, "conversation": "c"});
        let talks = json!({
            "talks": [{"session": "s", "chatId": talk, "startedAt": 1}],
            "kept": [{"chatId": kept, "closedAt": 1}],
        });
        for (path, holds) in [
            (
                crate::people::telegram_paths(dir.path(), &pid).tag,
                tag(&telegram),
            ),
            (
                crate::people::voice_paths(dir.path(), &pid).tag,
                tag(&voice),
            ),
            (crate::speaker::paths(dir.path(), &pid).chats, talks),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, holds.to_string()).unwrap();
        }
        let ties = Arc::new(ChannelTies {
            db: db.clone(),
            profile_dir: dir.path().to_owned(),
        });
        for (chat, why) in [
            (&group, Some("Telegram group's chat")),
            (&telegram, Some("answers Telegram")),
            (&voice, Some("voice chat")),
            (&talk, Some("voice chat")),
            (&kept, Some("voice chat")),
            (&plain, None),
        ] {
            // Whichever of the chats that go together it is.
            let got = ties.stays(&[plain.clone(), chat.clone()]);
            match why {
                Some(w) => assert!(got.as_ref().is_some_and(|g| g.contains(w)), "{w}: {got:?}"),
                None => assert_eq!(got, None),
            }
        }

        let mut services = Services::new();
        services.insert(db.clone());
        services.insert(Arc::new(Ties(ties)));
        let mut ops = OpRegistry::new();
        helm_chats::register_ops(&mut ops);
        let ctx = OpCtx {
            services: Arc::new(services),
            events: Arc::new(RecordingSink::default()),
        };
        let api = Dispatcher::new(ops, ctx, false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let to = dir.path().join("elsewhere");
        std::fs::create_dir_all(&to).unwrap();
        for (chat, why) in [
            (&group, "only in the group's own folder"),
            (&spoken, "only in the speakers' own folder"),
        ] {
            let e = rt
                .block_on(api.call_host("chat_set_folder", json!({"chatId": chat, "cwd": to})))
                .unwrap_err();
            assert!(e.message.contains(why), "{e:?}");
        }
        assert!(crate::tg_groups::in_group_area(&db, dir.path(), &group));
    }
}
