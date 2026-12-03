//! 主機唯讀探測(raychiutw/purrdr.host#167):Agent 偵測與模型目錄。app 經 SSH 時原本靠腳本做,搬進主機服務後兩種連線方式一樣。

use std::path::PathBuf;

use crate::agent_kind::AgentKind;
use crate::connection::error;
use crate::model_catalog;
use crate::protocol::{AgentsInstalledResult, ClientMessage, ErrorCode, InstalledAgent, ModelCatalogReadResult, ServerMessage};
use crate::transcript::TranscriptEnvironment;

pub(crate) struct HostProbe {
    home: Option<PathBuf>,
    claude_config_dir: Option<PathBuf>,
}

impl HostProbe {
    pub fn new(environment: &TranscriptEnvironment) -> Self {
        HostProbe {
            home: environment.home.clone(),
            claude_config_dir: environment.claude_config_dir.clone(),
        }
    }

    pub fn handle(&self, message: ClientMessage) -> ServerMessage {
        match message {
            ClientMessage::AgentsInstalled(request) => {
                let Some(home) = &self.home else {
                    return error(Some(request.request_id), ErrorCode::InternalError, "the home directory is unknown");
                };
                // 沒裝也逐一列出:收到回應就代表連得上主機，與「連不上」分得開。
                let agents = AgentKind::ALL
                    .iter()
                    .map(|agent| InstalledAgent {
                        agent: agent.herdr_name().to_owned(),
                        installed: home.join(agent.configuration_folder()).exists(),
                    })
                    .collect();
                ServerMessage::AgentsInstalledResult(AgentsInstalledResult {
                    request_id: request.request_id,
                    agents,
                })
            }
            ClientMessage::ModelCatalogRead(request) => {
                let configuration = self.claude_config_dir.clone().or_else(|| self.home.as_ref().map(|home| home.join(".claude")));
                ServerMessage::ModelCatalogReadResult(ModelCatalogReadResult {
                    request_id: request.request_id,
                    catalog: model_catalog::CATALOG_JSON.to_owned(),
                    claude_cache: configuration.and_then(|directory| model_catalog::read_claude_cache(&directory)),
                })
            }
            _ => error(None, ErrorCode::InternalError, "not a host probe request"),
        }
    }
}
