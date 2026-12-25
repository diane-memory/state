//! What a machine keeps out of the cloud, though it works in a cloud workspace.

use crate::analyze::FileInfo;
use crate::model::Body;

/// What this machine keeps out of the cloud (`STATE_WITHHOLD`, comma-separated, or `all`):
/// - `goals`: the line taken from each prompt (and from a TASK.md it points to);
/// - `plans`: the text of plan items (their count and status still go);
/// - `commits`: commit subjects and authors (sha, branch, files and times still go);
/// - `api`: export signatures, sent as fingerprints: other machines still learn *that* an API
///   changed and who depends on it, not what it says.
/// Paths, branches and the import graph always go: coordination is about them.
#[derive(Clone, Copy, Default, Debug)]
pub struct Withhold {
    pub goals: bool,
    pub plans: bool,
    pub commits: bool,
    pub api: bool,
}

pub fn withhold() -> Withhold {
    static W: std::sync::OnceLock<Withhold> = std::sync::OnceLock::new();
    *W.get_or_init(|| Withhold::parse(&std::env::var("STATE_WITHHOLD").unwrap_or_default()))
}

impl Withhold {
    pub fn parse(v: &str) -> Withhold {
        let has = |k: &str| v.split([',', ' ']).any(|x| x.trim().eq_ignore_ascii_case(k) || x.trim().eq_ignore_ascii_case("all"));
        Withhold { goals: has("goals"), plans: has("plans"), commits: has("commits"), api: has("api") }
    }

    pub fn any(&self) -> bool {
        self.goals || self.plans || self.commits || self.api
    }

    pub fn body(&self, b: &mut Body) {
        match b {
            Body::Intention { text, source, plan, .. } => {
                if self.goals && source == "prompt" && !text.is_empty() {
                    *text = "(goal kept on its machine)".into();
                }
                if self.plans {
                    for (i, p) in plan.iter_mut().enumerate() {
                        p.text = format!("step {}", i + 1);
                    }
                }
            }
            Body::Commit { commit } if self.commits => {
                commit.subject.clear();
                commit.author.clear();
            }
            Body::WorktreeState { wt } if self.commits => wt.subject.clear(),
            Body::Touched { file, recalled, .. } if self.api => {
                recalled.iter_mut().for_each(|p| (p.name, p.of, p.shape) = Default::default());
                file.iter_mut().for_each(|f| f.exports = f.exports.iter().map(|l| crate::analyze::api_line(l)).collect());
            }
            Body::ContractChanged { removed, added, exports, .. } if self.api => {
                for v in [removed, added, exports] {
                    *v = v.iter().map(|l| crate::analyze::api_line(l)).collect();
                }
            }
            // (it names functions and what they take)
            Body::ConflictChecked { evidence, .. } if self.api => *evidence = "(what it says is kept on its machine)".into(),
            _ => {}
        }
    }

    pub fn file(&self, f: &mut FileInfo) {
        if self.api {
            f.exports = f.exports.iter().map(|l| crate::analyze::api_line(l)).collect();
            // names of the API too: without them the cloud links direct imports only
            f.uses.clear();
            f.passes.clear();
            // (what its functions are called, and what they call)
            f.functions = None;
        }
    }
}
