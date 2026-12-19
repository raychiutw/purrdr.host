//! 啟用 Agent 的登記(raychiutw/purrdr.host#378、ADR-0033):主機記住「哪些裝置啟用了哪些 Agent」。
//!
//! 這裡是**純值狀態機**,不碰檔案系統與 herdr:輸入事件(某裝置啟用、停用、被撤銷、還原結果),輸出決策
//! (安裝或還原)。第一支裝置啟用時才裝、最後一支停用或被撤銷時才還原,中間的啟用與停用只改紀錄。
//! 實際的安裝與還原由 `agent_setup` 的執行器做;持久化只是把這個值寫成 JSON。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_file::write_atomically;

const FILE_NAME: &str = "agent-activations.json";

/// 要主機做的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// 把這種 Agent 需要的設定裝好(已裝好的項目由執行器略過)。
    Install,
    /// 還原 Purrdr 加的設定。
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decision {
    pub agent: String,
    pub action: Action,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Event<'a> {
    /// 某裝置啟用。`incomplete`:這種 Agent 目前有沒裝好、而且補得起來的項目(重複啟用就是「再試一次」)。
    Enable {
        device: &'a str,
        agent: &'a str,
        incomplete: bool,
    },
    Disable {
        device: &'a str,
        agent: &'a str,
    },
    /// 與裝置清單對帳:不在 `live`(已配對、已核准、未撤銷)裡的裝置視同被撤銷,也重送還沒還原成功的還原。
    Reconcile {
        live: &'a BTreeSet<String>,
    },
    /// 還原做完了;成功才不再重試。
    RestoreFinished {
        agent: &'a str,
        succeeded: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Activations {
    #[serde(default)]
    agents: BTreeMap<String, BTreeSet<String>>,
    /// 已決定要還原、但還沒確認還原成功的 Agent(還原失敗或服務中途結束時下次再試)。
    #[serde(default)]
    pending_restore: BTreeSet<String>,
}

fn decision(agent: &str, action: Action) -> Decision {
    Decision {
        agent: agent.to_owned(),
        action,
    }
}

impl Activations {
    pub fn apply(&mut self, event: Event<'_>) -> Vec<Decision> {
        match event {
            Event::Enable { device, agent, incomplete } => {
                // 再次啟用等於取消還沒做完的還原。
                self.pending_restore.remove(agent);
                let devices = self.agents.entry(agent.to_owned()).or_default();
                let first = devices.is_empty();
                devices.insert(device.to_owned());
                if first || incomplete {
                    vec![decision(agent, Action::Install)]
                } else {
                    Vec::new()
                }
            }
            Event::Disable { device, agent } => self.remove(device, Some(agent)),
            Event::Reconcile { live } => {
                let departed: BTreeSet<String> = self.agents.values().flatten().filter(|device| !live.contains(*device)).cloned().collect();
                let mut decisions: Vec<Decision> = departed.iter().flat_map(|device| self.remove(device, None)).collect();
                for agent in &self.pending_restore {
                    if !decisions.iter().any(|existing| &existing.agent == agent) {
                        decisions.push(decision(agent, Action::Restore));
                    }
                }
                decisions
            }
            Event::RestoreFinished { agent, succeeded } => {
                if succeeded {
                    self.pending_restore.remove(agent);
                }
                Vec::new()
            }
        }
    }

    /// 拿掉 `device` 在 `only`(沒指定就是所有 Agent)的紀錄;變成沒人用的 Agent 要還原。
    fn remove(&mut self, device: &str, only: Option<&str>) -> Vec<Decision> {
        let mut decisions = Vec::new();
        for (agent, devices) in &mut self.agents {
            if only.is_some_and(|only| only != agent) {
                continue;
            }
            if devices.remove(device) && devices.is_empty() {
                decisions.push(decision(agent, Action::Restore));
            }
        }
        self.agents.retain(|_, devices| !devices.is_empty());
        for pending in &decisions {
            self.pending_restore.insert(pending.agent.clone());
        }
        decisions
    }

    /// 這支裝置是否啟用了 `agent`。
    pub fn is_enabled(&self, device: &str, agent: &str) -> bool {
        self.agents.get(agent).is_some_and(|devices| devices.contains(device))
    }

    /// 啟用 `agent` 的裝置數。
    pub fn device_count(&self, agent: &str) -> usize {
        self.agents.get(agent).map_or(0, BTreeSet::len)
    }

    /// 有任何裝置啟用中的 Agent。
    #[cfg(test)]
    pub fn active_agents(&self) -> Vec<String> {
        self.agents.keys().cloned().collect()
    }
}

#[derive(Debug)]
pub(crate) struct StoreFailure(pub String);

/// 紀錄的檔案(`<狀態資料夾>/agent-activations.json`,原子寫入)。
#[derive(Debug, Clone)]
pub(crate) struct ActivationStore {
    path: PathBuf,
}

impl ActivationStore {
    pub fn new(state_directory: &Path) -> Self {
        ActivationStore {
            path: state_directory.join(FILE_NAME),
        }
    }

    /// 沒有檔案是空紀錄;檔案壞了回錯(不在不明的紀錄上動手,也不覆寫它)。
    pub fn load(&self) -> Result<Activations, StoreFailure> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| StoreFailure("the agent activation record is unreadable".to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Activations::default()),
            Err(error) => Err(StoreFailure(format!("the agent activation record cannot be read: {error}"))),
        }
    }

    pub fn save(&self, activations: &Activations) -> Result<(), StoreFailure> {
        let contents = serde_json::to_vec(activations).map_err(|error| StoreFailure(error.to_string()))?;
        write_atomically(&self.path, &contents).map_err(|error| StoreFailure(format!("cannot write the agent activation record: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(devices: &[&str]) -> BTreeSet<String> {
        devices.iter().map(|device| (*device).to_owned()).collect()
    }

    fn install(agent: &str) -> Decision {
        Decision {
            agent: agent.to_owned(),
            action: Action::Install,
        }
    }

    fn restore(agent: &str) -> Decision {
        Decision {
            agent: agent.to_owned(),
            action: Action::Restore,
        }
    }

    /// 一步:事件與預期決策(`None` 表示事件是「某裝置啟用且設定完整」之類的簡寫由 `Step` 展開)。
    enum Step {
        Enable(&'static str, &'static str),
        EnableIncomplete(&'static str, &'static str),
        Disable(&'static str, &'static str),
        Revoke(&'static str),
    }

    fn run(steps: &[(Step, Vec<Decision>)]) -> Activations {
        let mut activations = Activations::default();
        // 裝置清單:啟用過的裝置;撤銷就是從清單拿掉再對帳(同正式流程,撤銷一律經對帳)。
        let mut devices = BTreeSet::new();
        for (index, (step, expected)) in steps.iter().enumerate() {
            if let Step::Enable(device, _) | Step::EnableIncomplete(device, _) = step {
                devices.insert((*device).to_owned());
            }
            let decisions = match step {
                Step::Enable(device, agent) => activations.apply(Event::Enable {
                    device,
                    agent,
                    incomplete: false,
                }),
                Step::EnableIncomplete(device, agent) => activations.apply(Event::Enable {
                    device,
                    agent,
                    incomplete: true,
                }),
                Step::Disable(device, agent) => activations.apply(Event::Disable { device, agent }),
                Step::Revoke(device) => {
                    devices.remove(*device);
                    activations.apply(Event::Reconcile { live: &devices })
                }
            };
            assert_eq!(&decisions, expected, "第 {index} 步");
        }
        activations
    }

    #[test]
    fn first_device_enabling_installs() {
        let activations = run(&[(Step::Enable("a", "claude"), vec![install("claude")])]);

        assert!(activations.is_enabled("a", "claude"));
        assert_eq!(activations.device_count("claude"), 1);
    }

    #[test]
    fn second_device_enabling_only_records() {
        let activations = run(&[(Step::Enable("a", "claude"), vec![install("claude")]), (Step::Enable("b", "claude"), vec![])]);

        assert_eq!(activations.device_count("claude"), 2);
    }

    #[test]
    fn disabling_while_another_device_remains_only_records() {
        let activations = run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::Enable("b", "claude"), vec![]),
            (Step::Disable("a", "claude"), vec![]),
        ]);

        assert!(!activations.is_enabled("a", "claude"));
        assert!(activations.is_enabled("b", "claude"));
    }

    #[test]
    fn the_last_device_disabling_restores() {
        let activations = run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::Enable("b", "claude"), vec![]),
            (Step::Disable("a", "claude"), vec![]),
            (Step::Disable("b", "claude"), vec![restore("claude")]),
        ]);

        assert_eq!(activations.device_count("claude"), 0);
        assert!(activations.active_agents().is_empty());
    }

    #[test]
    fn revoking_the_last_device_restores_and_revoking_another_only_records() {
        run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::Enable("b", "claude"), vec![]),
            (Step::Revoke("a"), vec![]),
            (Step::Revoke("b"), vec![restore("claude")]),
        ]);
    }

    #[test]
    fn revoking_a_device_removes_it_from_every_agent() {
        let activations = run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::Enable("a", "codex"), vec![install("codex")]),
            (Step::Enable("b", "codex"), vec![]),
            (Step::Revoke("a"), vec![restore("claude")]),
        ]);

        assert_eq!(activations.device_count("codex"), 1);
    }

    #[test]
    fn repeating_enable_or_disable_is_idempotent() {
        let activations = run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::Enable("a", "claude"), vec![]),
            (Step::Disable("a", "claude"), vec![restore("claude")]),
            (Step::Disable("a", "claude"), vec![]),
        ]);

        assert_eq!(activations.device_count("claude"), 0);
    }

    #[test]
    fn enabling_again_while_incomplete_installs_again_to_fill_the_gaps() {
        let activations = run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::EnableIncomplete("a", "claude"), vec![install("claude")]),
            (Step::EnableIncomplete("b", "claude"), vec![install("claude")]),
        ]);

        // 失敗不會讓紀錄消失,也不會多記一筆。
        assert_eq!(activations.device_count("claude"), 2);
    }

    #[test]
    fn agents_are_independent() {
        run(&[
            (Step::Enable("a", "claude"), vec![install("claude")]),
            (Step::Enable("a", "codex"), vec![install("codex")]),
            (Step::Disable("a", "claude"), vec![restore("claude")]),
        ]);
    }

    #[test]
    fn reconcile_treats_devices_missing_from_the_device_list_as_revoked() {
        let mut activations = Activations::default();
        activations.apply(Event::Enable {
            device: "a",
            agent: "claude",
            incomplete: false,
        });
        activations.apply(Event::Enable {
            device: "b",
            agent: "claude",
            incomplete: false,
        });

        // b 被 `purrdr revoke`(另一個程序)撤銷:只剩 a,不還原。
        assert_eq!(activations.apply(Event::Reconcile { live: &live(&["a"]) }), vec![]);
        // a 也不在了:最後一支,還原。
        assert_eq!(activations.apply(Event::Reconcile { live: &live(&[]) }), vec![restore("claude")]);
    }

    #[test]
    fn a_restore_that_did_not_finish_is_decided_again_on_the_next_reconcile() {
        let mut activations = Activations::default();
        activations.apply(Event::Enable {
            device: "a",
            agent: "claude",
            incomplete: false,
        });
        assert_eq!(activations.apply(Event::Disable { device: "a", agent: "claude" }), vec![restore("claude")]);

        // 還原失敗:下次對帳再來一次。
        activations.apply(Event::RestoreFinished {
            agent: "claude",
            succeeded: false,
        });
        assert_eq!(activations.apply(Event::Reconcile { live: &live(&["a"]) }), vec![restore("claude")]);

        // 還原成功:不再重試。
        activations.apply(Event::RestoreFinished {
            agent: "claude",
            succeeded: true,
        });
        assert_eq!(activations.apply(Event::Reconcile { live: &live(&["a"]) }), vec![]);
    }

    #[test]
    fn enabling_again_cancels_a_pending_restore() {
        let mut activations = Activations::default();
        activations.apply(Event::Enable {
            device: "a",
            agent: "claude",
            incomplete: false,
        });
        activations.apply(Event::Disable { device: "a", agent: "claude" });
        activations.apply(Event::RestoreFinished {
            agent: "claude",
            succeeded: false,
        });

        assert_eq!(
            activations.apply(Event::Enable {
                device: "b",
                agent: "claude",
                incomplete: false
            }),
            vec![install("claude")]
        );
        assert_eq!(activations.apply(Event::Reconcile { live: &live(&["b"]) }), vec![]);
    }

    #[test]
    fn the_record_survives_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let store = ActivationStore::new(directory.path());
        assert_eq!(store.load().unwrap(), Activations::default());

        let mut activations = Activations::default();
        activations.apply(Event::Enable {
            device: "a",
            agent: "claude",
            incomplete: false,
        });
        activations.apply(Event::Enable {
            device: "b",
            agent: "codex",
            incomplete: false,
        });
        activations.apply(Event::Disable { device: "b", agent: "codex" });
        store.save(&activations).unwrap();

        let reloaded = ActivationStore::new(directory.path()).load().unwrap();
        assert_eq!(reloaded, activations);
        assert!(reloaded.is_enabled("a", "claude"));
        assert_eq!(reloaded.device_count("codex"), 0);
    }

    #[test]
    fn a_corrupt_record_is_an_error_and_is_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join(FILE_NAME), b"{not json").unwrap();

        assert!(ActivationStore::new(directory.path()).load().is_err());
        assert_eq!(std::fs::read(directory.path().join(FILE_NAME)).unwrap(), b"{not json");
    }
}
