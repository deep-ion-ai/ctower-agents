//! Recursos da máquina do hub (`hub.resources.get`, #379): o mesmo
//! [`MachineResources`] que cada ambiente informa, lido da máquina do
//! `cthubd`. Os volumes são os da pasta de configuração, da pasta de dados
//! (o `hub.db`), do `docs_dir` e da raiz.

use ct_resources::{MachineResources, ResourceCollector, VolumeRole};
use std::path::PathBuf;
use std::sync::Mutex;

/// Coletor dos recursos da máquina do hub.
pub struct HubResources {
    collector: Mutex<ResourceCollector>,
}

impl HubResources {
    /// `config` e `data` são as pastas do hub (`Dirs`); `docs` é o
    /// `docs_dir`, se configurado.
    pub fn new(config: PathBuf, data: PathBuf, docs: Option<PathBuf>) -> Self {
        HubResources {
            collector: Mutex::new(ResourceCollector::new(roles(config, data, docs))),
        }
    }

    /// Lê a máquina agora. Bloqueante (`statvfs` dos volumes): num runtime
    /// assíncrono, em `spawn_blocking`.
    pub fn collect(&self) -> MachineResources {
        self.collector
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .collect()
    }
}

/// Lê a máquina do hub num `spawn_blocking` (fora do lock do `hub.db`);
/// `None` sem coletor (testes).
pub async fn read(r: Option<std::sync::Arc<HubResources>>) -> Option<MachineResources> {
    let r = r?;
    tokio::task::spawn_blocking(move || r.collect()).await.ok()
}

/// Os papéis dos volumes do hub; a raiz entra pelo coletor.
fn roles(config: PathBuf, data: PathBuf, docs: Option<PathBuf>) -> Vec<(VolumeRole, PathBuf)> {
    let mut roles = vec![(VolumeRole::Config, config), (VolumeRole::Data, data)];
    if let Some(d) = docs {
        roles.push((VolumeRole::Docs, d));
    }
    roles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn papeis_do_hub() {
        let r = roles("/c".into(), "/d".into(), Some("/docs".into()));
        assert_eq!(
            r,
            vec![
                (VolumeRole::Config, PathBuf::from("/c")),
                (VolumeRole::Data, PathBuf::from("/d")),
                (VolumeRole::Docs, PathBuf::from("/docs")),
            ]
        );
        assert_eq!(roles("/c".into(), "/d".into(), None).len(), 2);
    }

    /// Leitura real: a pasta de dados aparece num volume com o papel `data`
    /// (ou fica de fora num sistema de arquivos que a lista de discos não
    /// traz, como um tmpfs), e a raiz sempre aparece.
    #[test]
    fn coleta_real_com_os_papeis_do_hub() {
        let d = tempfile::tempdir().unwrap();
        let r = HubResources::new(d.path().join("config"), d.path().join("data"), None).collect();
        assert!(r.cpu.cores > 0);
        assert!(r
            .volumes
            .iter()
            .any(|v| v.roles.contains(&VolumeRole::Root)));
        assert!(!r
            .volumes
            .iter()
            .any(|v| v.roles.contains(&VolumeRole::Docs)));
    }
}
