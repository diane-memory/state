//! What the log holds of recalls, and how the state folds it (`State::apply`): functions of the state and the
//! event alone.

use crate::model::{Ms, Notification, State};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The kind of a notice that a recall concerns an agent. Its first reference is the recall's id.
pub const KIND: &str = "recall";

/// What the code is known by (`syntax::functions::Func`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Print {
    pub scheme: u8,
    pub tokens: u32,
    pub exact: String,
    pub shape: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sketch: Vec<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Recall {
    pub id: String,
    /// the file it was called back in, and its name there
    pub resource: String,
    pub name: String,
    #[serde(default)]
    pub line: u32,
    pub why: String,
    pub by: String,
    pub created: Ms,
    pub print: Print,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
    /// whom it was told, and what of their work it was about
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub told: BTreeMap<String, Vec<Part>>,
    /// those of them who have read it
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub heard: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Closed {
    pub by: String,
    pub at: Ms,
    #[serde(default)]
    pub note: String,
}

/// A piece of somebody's work that a recall is about.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Part {
    pub recall: String,
    pub worktree: String,
    pub file: String,
    /// the function; empty: the file as a whole, or a name its machine keeps to itself
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// `has`: the recalled code itself; `uses`; `copy`: the same code elsewhere; `alike`: a changed copy
    pub how: String,
    /// what it uses, if that is a copy with another name
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub of: String,
    /// of a changed copy: its own shape when it was found. Once it has another, somebody has seen to it
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shape: String,
}

impl Part {
    /// The same place in the same worktree, whatever its text is now.
    pub(super) fn is(&self, o: &Part) -> bool {
        (&self.worktree, &self.file, &self.name, &self.how) == (&o.worktree, &o.file, &o.name, &o.how)
    }
}

impl Recall {
    pub fn is_open(&self) -> bool {
        self.closed.is_none()
    }
}

fn repo(res: &str) -> &str {
    res.split('/').next().unwrap_or(res)
}

impl State {
    /// The open recalls of code in the repository of `res`.
    pub fn open_recalls<'a>(&'a self, res: &'a str) -> impl Iterator<Item = &'a Recall> {
        self.recalls.values().filter(move |r| r.is_open() && repo(&r.resource) == repo(res))
    }

    pub(crate) fn recall_made(&mut self, r: &Recall) {
        self.recalls.insert(r.id.clone(), r.clone());
    }

    pub(crate) fn recall_over(&mut self, id: &str, closed: Closed) {
        if let Some(r) = self.recalls.get_mut(id) {
            r.closed = Some(closed);
        }
    }

    /// Whom a recall was told, and of what, is what its notices say.
    pub(crate) fn recall_told(&mut self, n: &Notification) {
        let Some(r) = n.refs.first().filter(|_| n.kind == KIND).and_then(|id| self.recalls.get_mut(id)) else { return };
        let told = r.told.entry(n.agent.clone()).or_default();
        let new: Vec<Part> = n.parts.iter().filter(|p| !told.iter().any(|t| t.is(p))).cloned().collect();
        told.extend(new);
    }

    /// The notice `id` was read.
    pub(crate) fn recall_heard(&mut self, id: &str) {
        let Some(n) = self.notifications.get(id).filter(|n| n.kind == KIND) else { return };
        if let Some(r) = n.refs.first().and_then(|id| self.recalls.get_mut(id)) {
            r.heard.insert(n.agent.clone());
        }
    }

    pub(crate) fn forget_recalls(&mut self, before: Ms) {
        self.recalls.retain(|_, r| r.closed.as_ref().is_none_or(|c| c.at >= before));
    }
}
