//! One set of projects for every PC of the household.
//!
//! Each PC gives a project an id of its own, so the same board carries a different id on every PC.
//! A list that holds the chats of all of them shows a board once: under this PC's id when this PC
//! has it, else under the id of one of the PCs that do (always the same one). Boards are the same
//! when they are the same project of the task board; folders when they have the same name.

use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;

struct Member {
    /// The PC the project is on; empty for this one, which sorts it before every other.
    device: String,
    id: String,
}

/// Which project of which PC is which. See the module notes.
#[derive(Default)]
pub struct JoinedProjects {
    groups: Vec<Vec<Member>>,
    /// (device, that device's own id) to a place in `groups`.
    of: HashMap<(String, String), usize>,
}

impl JoinedProjects {
    pub fn load(conn: &Connection) -> rusqlite::Result<JoinedProjects> {
        let read = |sql: &str| -> rusqlite::Result<Vec<[String; 5]>> {
            let mut q = conn.prepare(sql)?;
            let rows = q.query_map([], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])
            })?;
            rows.collect()
        };
        // The task board's table belongs to the projects crate; a database without it has no boards.
        let mut all = read(
            "SELECT '', p.id, p.kind, p.name, COALESCE(b.board_project_id, '')
             FROM projects p LEFT JOIN board_projects b ON b.project_id = p.id",
        )
        .or_else(|_| read("SELECT '', id, kind, name, '' FROM projects"))?;
        all.extend(read(
            "SELECT device_uid, project_id, kind, name, shared_id FROM mirror_projects",
        )?);
        Ok(Self::join(all))
    }

    /// Rows of `[device, id, kind, name, shared id]`.
    fn join(rows: Vec<[String; 5]>) -> JoinedProjects {
        let mut by_key: BTreeMap<String, Vec<Member>> = BTreeMap::new();
        for [device, id, kind, name, shared] in rows {
            let key = if kind == "folder" {
                format!("folder {}", name.trim().to_lowercase())
            } else if shared.is_empty() {
                format!("own {device} {id}")
            } else {
                format!("board {shared}")
            };
            by_key.entry(key).or_default().push(Member { device, id });
        }
        let mut out = JoinedProjects::default();
        for mut members in by_key.into_values() {
            members.sort_by(|a, b| (&a.device, &a.id).cmp(&(&b.device, &b.id)));
            // Two folders of one PC with the same name: nobody can say which of them another PC's
            // is, so all of them stay apart.
            let clash = members.windows(2).any(|w| w[0].device == w[1].device);
            let groups: Vec<Vec<Member>> = if clash {
                members.into_iter().map(|m| vec![m]).collect()
            } else {
                vec![members]
            };
            for g in groups {
                for m in &g {
                    out.of
                        .insert((m.device.clone(), m.id.clone()), out.groups.len());
                }
                out.groups.push(g);
            }
        }
        out
    }

    /// The id a list of every PC's chats shows a device's project under. A project the device did
    /// not name (a closed board, say) keeps its own.
    pub fn shown<'a>(&'a self, device: &str, id: &'a str) -> &'a str {
        self.of
            .get(&(device.to_owned(), id.to_owned()))
            .map_or(id, |g| self.groups[*g][0].id.as_str())
    }

    /// Whether this PC has the project itself.
    pub fn is_here(&self, device: &str, id: &str) -> bool {
        self.of
            .get(&(device.to_owned(), id.to_owned()))
            .is_some_and(|g| self.groups[*g][0].device.is_empty())
    }

    /// The device's own id for a project shown here, or `None` when it does not have it.
    pub fn there<'a>(&'a self, device: &str, shown: &'a str) -> Option<&'a str> {
        if self.of.contains_key(&(device.to_owned(), shown.to_owned())) {
            return Some(shown);
        }
        self.groups
            .iter()
            .filter(|g| g.iter().any(|m| m.id == shown))
            .find_map(|g| g.iter().find(|m| m.device == device))
            .map(|m| m.id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_is_one_group_on_every_pc() {
        let row = |d: &str, id: &str, kind: &str, name: &str, shared: &str| {
            [d, id, kind, name, shared].map(str::to_owned)
        };
        let j = JoinedProjects::join(vec![
            row("", "h1", "board", "Garden", "s1"),
            row("", "h2", "folder", "Site", ""),
            row("", "h3", "folder", "Twice", ""),
            row("", "h4", "folder", "Twice", ""),
            row("laptop", "l1", "board", "Garden (renamed)", "s1"),
            row("laptop", "l2", "folder", "site", ""),
            row("laptop", "l3", "folder", "Twice", ""),
            row("laptop", "l4", "board", "Trip", "s2"),
            row("laptop", "l5", "board", "Garden", ""),
            row("attic", "a4", "board", "Trip", "s2"),
        ]);
        // (device, its id, the id shown, whether this PC has it)
        for (device, id, shown, here) in [
            ("laptop", "l1", "h1", true),
            ("laptop", "l2", "h2", true),
            ("laptop", "l3", "l3", false),
            ("laptop", "l4", "a4", false),
            ("attic", "a4", "a4", false),
            // A board an older version sent without its shared id is never guessed by name.
            ("laptop", "l5", "l5", false),
            ("laptop", "unheard-of", "unheard-of", false),
        ] {
            assert_eq!(j.shown(device, id), shown, "{device} {id}");
            assert_eq!(j.is_here(device, id), here, "{device} {id}");
        }
        for (device, shown, own) in [
            ("laptop", "h1", Some("l1")),
            ("laptop", "a4", Some("l4")),
            ("laptop", "l1", Some("l1")),
            ("attic", "h1", None),
            ("", "l1", Some("h1")),
            ("", "a4", None),
        ] {
            assert_eq!(j.there(device, shown), own, "{device} {shown}");
        }
    }
}
