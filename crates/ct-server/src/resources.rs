//! Recursos da máquina do ambiente (`env.resources`, #378): a máquina e os
//! volumes ([`ct_resources::MachineResources`]), o disco ocupado pelo
//! Control Tower ([`CtUsage`]) e a CPU e memória de cada sessão viva.
//!
//! - A máquina e os processos são lidos a cada chamada (barato, em
//!   `spawn_blocking`).
//! - O uso do disco é caro: [`spawn_usage`] mede logo depois do boot e
//!   depois a cada `[resources].usage_interval_minutes`, e a leitura só
//!   devolve o último valor. Antes da primeira medição, `ct_usage` sai
//!   ausente.
//! - Os processos de uma sessão são a árvore a partir do PID da PTY dela
//!   (o agente e tudo o que ele abriu). Sessão viva no ledger sem PTY neste
//!   daemon sai sem números.

use ct_resources::{
    CtUsage, MachineResources, ProcessSampler, ResourceCollector, ResourcesSnapshot, TreeUsage,
    UsagePaths, VolumeRole,
};
use ct_sessions::{Sessions, SessionsError};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Resposta de `env.resources`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EnvResources {
    pub machine: MachineResources,
    /// Disco ocupado pelo Control Tower, da última medição em segundo plano;
    /// ausente antes da primeira (ou com a medição desligada).
    pub ct_usage: Option<CtUsage>,
    /// Uma linha por sessão viva.
    pub sessions: Vec<SessionResources>,
    /// Quando esta resposta foi montada (ms desde a época, relógio do
    /// ambiente): a idade do `ct_usage` é `collected_at - measured_at`.
    pub collected_at: i64,
}

/// CPU e memória de uma sessão viva.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SessionResources {
    pub session_id: String,
    pub project_id: i64,
    /// Nome do projeto.
    pub project: String,
    pub work_item_id: i64,
    pub gh_number: i64,
    /// Chave da issue no rastreador (`378` no GitHub, `ACME-123` no Jira).
    pub issue: String,
    /// Agente da sessão.
    pub agent: ct_core::Tool,
    pub state: ct_core::SessionState,
    /// PID da PTY (o agente); `None` = a sessão não tem PTY neste daemon.
    pub pid: Option<u32>,
    /// Soma da árvore de processos; `None` = sem PTY ou o processo já saiu.
    pub usage: Option<TreeUsage>,
}

/// Coletor da máquina, dos processos e do último uso medido.
pub struct Resources {
    sessions: Sessions,
    machine: Mutex<ResourceCollector>,
    processes: Mutex<ProcessSampler>,
    usage: RwLock<Option<CtUsage>>,
    /// Uma medição do disco por vez.
    measuring: Mutex<()>,
}

impl Resources {
    /// Papéis dos volumes vindos do daemon: a raiz dos worktrees, a pasta de
    /// configuração e a de docs (a raiz do sistema entra sozinha).
    pub fn new(sessions: Sessions) -> Self {
        let cfg = sessions.config();
        let mut roles = vec![
            (VolumeRole::Worktrees, cfg.worktrees_root.clone()),
            (VolumeRole::Config, cfg.dirs.config.clone()),
        ];
        if let Some(docs) = &cfg.docs_root {
            roles.push((VolumeRole::Docs, docs.clone()));
        }
        Resources {
            machine: Mutex::new(ResourceCollector::new(roles)),
            processes: Mutex::new(ProcessSampler::new()),
            usage: RwLock::new(None),
            measuring: Mutex::new(()),
            sessions,
        }
    }

    /// O último uso medido.
    pub fn usage(&self) -> Option<CtUsage> {
        *self.usage.read().unwrap_or_else(|e| e.into_inner())
    }

    /// O retrato compacto para o hub (#379): a máquina agora e o último uso
    /// medido, sem os processos. Bloqueante (`statvfs` dos volumes).
    pub fn snapshot(&self) -> ResourcesSnapshot {
        ResourcesSnapshot {
            machine: self.collect_machine(),
            ct_usage: self.usage(),
            collected_at: ct_core::now_ms(),
        }
    }

    fn collect_machine(&self) -> MachineResources {
        self.machine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .collect()
    }

    /// Lê a máquina e os processos agora, sem varrer o disco. Bloqueante.
    pub fn read(&self) -> Result<EnvResources, SessionsError> {
        let machine = self.collect_machine();
        let sessions = self.session_rows()?;
        Ok(EnvResources {
            machine,
            ct_usage: self.usage(),
            sessions,
            collected_at: ct_core::now_ms(),
        })
    }

    fn session_rows(&self) -> Result<Vec<SessionResources>, SessionsError> {
        let live = {
            let l = self.sessions.ledger_read();
            let mut rows = Vec::new();
            for s in l.live_sessions()? {
                let wi = l.get_work_item(s.work_item_id)?;
                let project = l.get_project(wi.project_id)?;
                rows.push((s, wi, project));
            }
            rows
        };
        if live.is_empty() {
            return Ok(Vec::new());
        }
        let table = self
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sample();
        let mut out: Vec<SessionResources> = live
            .into_iter()
            .map(|(s, wi, project)| {
                let pid = self.sessions.pty(&s.id).and_then(|p| p.pid());
                SessionResources {
                    usage: pid.and_then(|pid| table.tree(pid)),
                    pid,
                    issue: ct_core::item_key(&project.tracker_ref(), wi.gh_number),
                    project: project.name,
                    project_id: project.id,
                    work_item_id: wi.id,
                    gh_number: wi.gh_number,
                    agent: s.tool,
                    state: s.state,
                    session_id: s.id,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            (a.project.as_str(), a.gh_number, a.session_id.as_str()).cmp(&(
                b.project.as_str(),
                b.gh_number,
                b.session_id.as_str(),
            ))
        });
        Ok(out)
    }

    /// O que a medição do disco varre: a raiz dos worktrees, os backups dos
    /// transcripts e as pastas de transcript do agente das worktrees e do
    /// gestor.
    pub fn usage_paths(&self) -> UsagePaths {
        let cfg = self.sessions.config();
        let mut transcripts = vec![cfg.dirs.transcripts()];
        transcripts.extend(agent_transcript_dirs(
            cfg.agent_home.transcripts_root.as_deref(),
            &[&cfg.worktrees_root, &cfg.gestor_dir],
        ));
        UsagePaths {
            worktrees_root: cfg.worktrees_root.clone(),
            transcripts,
        }
    }

    /// Mede o disco agora e guarda o resultado. Bloqueante (varre as pastas).
    pub fn measure_usage(&self) -> CtUsage {
        let _one = self.measuring.lock().unwrap_or_else(|e| e.into_inner());
        let started = Instant::now();
        let bytes = ct_resources::usage::measure(&self.usage_paths());
        let usage = CtUsage {
            worktrees: bytes.worktrees,
            target: bytes.target,
            transcripts: bytes.transcripts,
            measured_at: ct_core::now_ms(),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        *self.usage.write().unwrap_or_else(|e| e.into_inner()) = Some(usage);
        usage
    }
}

/// Pastas de transcript do agente dentro de `transcripts_root` cujo nome é
/// o slug de uma das `roots` ou começa por ele seguido de `-` (as das
/// worktrees debaixo da raiz). Um caminho irmão com o mesmo prefixo
/// (`worktrees-old`) também entra: o slug não distingue `/` de `-`.
fn agent_transcript_dirs(
    transcripts_root: Option<&std::path::Path>,
    roots: &[&PathBuf],
) -> Vec<PathBuf> {
    let Some(root) = transcripts_root else {
        return Vec::new();
    };
    let Ok(runtime) = ct_sessions::agent_runtime(ct_sessions::AGENT_TOOL) else {
        return Vec::new();
    };
    let slugs: Vec<String> = roots
        .iter()
        .filter_map(|r| {
            let dirs = runtime.transcript_dirs_for(root, &r.to_string_lossy(), &[]);
            dirs.first()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .filter(|s| !s.is_empty())
        .collect();
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            slugs.iter().any(|s| {
                name == *s
                    || name
                        .strip_prefix(s.as_str())
                        .is_some_and(|r| r.starts_with('-'))
            })
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// Mede o disco logo depois do boot e depois a cada `every`.
pub fn spawn_usage(resources: Arc<Resources>, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let r = Arc::clone(&resources);
            match tokio::task::spawn_blocking(move || r.measure_usage()).await {
                Ok(u) => tracing::debug!(
                    "recursos: uso do disco medido em {} ms (worktrees {}, target {}, \
                     transcripts {})",
                    u.duration_ms,
                    u.worktrees,
                    u.target,
                    u.transcripts
                ),
                Err(e) => tracing::warn!("recursos: medição do disco falhou: {e}"),
            }
            tokio::time::sleep(every).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcripts_do_agente_pelo_slug_da_raiz() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("projects");
        let wt = PathBuf::from("/srv/wt");
        let gestor = PathBuf::from("/srv/data/gestor");
        for name in [
            "-srv-wt",
            "-srv-wt-acme-web-feat--1-x",
            "-srv-data-gestor",
            "-srv-wtx",           // outro caminho (/srv/wtx)
            "-home-fulano-outro", // sessão fora do Control Tower
        ] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        std::fs::write(root.join("-srv-wt-arquivo"), b"x").unwrap();
        let got: Vec<String> = agent_transcript_dirs(Some(&root), &[&wt, &gestor])
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            got,
            vec!["-srv-data-gestor", "-srv-wt", "-srv-wt-acme-web-feat--1-x"]
        );
        assert!(agent_transcript_dirs(None, &[&wt]).is_empty());
        assert!(agent_transcript_dirs(Some(&d.path().join("nada")), &[&wt]).is_empty());
    }
}
