// The one saved launch group: which characters start together, in what order, with which
// launch options and where their windows go. Holds no secrets (only ids, options, geometry).
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

pub const MAX_MEMBERS: usize = 50;
pub const MAX_DELAY_SECS: u32 = 120;
const MAX_NAME: usize = 40;
const MAX_COORD: i32 = 20000;
const MAX_SIZE: u32 = 20000;

/// Where to put a client window. Physical screen pixels; size is optional (keep the client's own).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct WindowPos {
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub w: Option<u32>,
    #[serde(default)]
    pub h: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GroupMember {
    pub account_id: String,
    pub character_id: String,
    /// Options for this character *when launched through the group* (client id -> options).
    #[serde(default)]
    pub args: HashMap<String, String>,
    #[serde(default)]
    pub pos: Option<WindowPos>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LaunchGroup {
    /// Stable id; empty from the UI for a brand-new group (the backend assigns one).
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Pause between starting one member and the next.
    pub delay_secs: u32,
    /// Group-wide options per client; used for members that have no options of their own here.
    #[serde(default)]
    pub args: HashMap<String, String>,
    #[serde(default)]
    pub members: Vec<GroupMember>,
}

impl Default for LaunchGroup {
    fn default() -> Self {
        LaunchGroup { id: String::new(), name: "My group".into(), delay_secs: 3, args: HashMap::new(), members: Vec::new() }
    }
}

/// First option string in the chain that isn't blank; "" if none.
pub fn first_nonblank(chain: &[Option<&String>]) -> String {
    chain.iter().flatten().find(|s| !s.trim().is_empty()).map(|s| s.to_string()).unwrap_or_default()
}

fn clean_args(m: &mut HashMap<String, String>) {
    m.retain(|_, v| {
        *v = v.trim().to_string();
        !v.is_empty()
    });
}

impl LaunchGroup {
    /// Tidies whatever the UI sent: trims, caps, drops duplicates, clamps numbers.
    pub fn sanitize(mut self) -> Self {
        let name: String = self.name.trim().chars().take(MAX_NAME).collect();
        self.name = if name.is_empty() { "My group".into() } else { name };
        self.delay_secs = self.delay_secs.min(MAX_DELAY_SECS);
        clean_args(&mut self.args);
        let mut seen = HashSet::new();
        self.members.retain(|m| seen.insert(m.character_id.clone()));
        self.members.truncate(MAX_MEMBERS);
        for m in &mut self.members {
            clean_args(&mut m.args);
            m.pos = m.pos.map(|p| WindowPos {
                x: p.x.clamp(-MAX_COORD, MAX_COORD),
                y: p.y.clamp(-MAX_COORD, MAX_COORD),
                w: p.w.filter(|v| *v > 0).map(|v| v.min(MAX_SIZE)),
                h: p.h.filter(|v| *v > 0).map(|v| v.min(MAX_SIZE)),
            });
        }
        self
    }

    /// Removes members whose account / character no longer exists.
    pub fn prune(&mut self, exists: impl Fn(&str, &str) -> bool) {
        self.members.retain(|m| exists(&m.account_id, &m.character_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(a: &str, c: &str) -> GroupMember {
        GroupMember { account_id: a.into(), character_id: c.into(), args: HashMap::new(), pos: None }
    }

    #[test]
    fn option_chain_takes_first_non_blank() {
        let (a, b, c, blank) = ("A".to_string(), "B".to_string(), "C".to_string(), "  ".to_string());
        assert_eq!(first_nonblank(&[Some(&a), Some(&b), Some(&c)]), "A");
        assert_eq!(first_nonblank(&[None, Some(&blank), Some(&b), Some(&c)]), "B");
        assert_eq!(first_nonblank(&[None, None, None, Some(&c)]), "C");
        assert_eq!(first_nonblank(&[None, Some(&blank)]), "");
    }

    #[test]
    fn sanitize_cleans_up() {
        let mut g = LaunchGroup { name: "   ".into(), delay_secs: 9999, ..Default::default() };
        g.args.insert("runelite".into(), "  --x  ".into());
        g.args.insert("official".into(), "   ".into());
        let mut a = m("a", "1");
        a.pos = Some(WindowPos { x: -99999, y: 5, w: Some(0), h: Some(99999) });
        g.members = vec![a, m("a", "1"), m("b", "2")];
        let g = g.sanitize();
        assert_eq!(g.name, "My group");
        assert_eq!(g.delay_secs, MAX_DELAY_SECS);
        assert_eq!(g.args.len(), 1);
        assert_eq!(g.args["runelite"], "--x");
        assert_eq!(g.members.len(), 2);
        assert_eq!(g.members[0].pos, Some(WindowPos { x: -MAX_COORD, y: 5, w: None, h: Some(MAX_SIZE) }));
    }

    #[test]
    fn prune_drops_missing_and_keeps_order() {
        let mut g = LaunchGroup { members: vec![m("a", "1"), m("a", "2"), m("b", "3")], ..Default::default() };
        g.prune(|_, c| c != "2");
        let ids: Vec<_> = g.members.iter().map(|x| x.character_id.as_str()).collect();
        assert_eq!(ids, ["1", "3"]);
    }

    #[test]
    fn old_files_without_group_fields_load() {
        let g: LaunchGroup = serde_json::from_str(r#"{"name":"x","delaySecs":2}"#).unwrap();
        assert!(g.members.is_empty() && g.args.is_empty());
    }
}
