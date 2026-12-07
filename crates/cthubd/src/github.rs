//! Sync com o GitHub de todos os projetos GitHub do `hub.db`. Busca sem o
//! lock do `hub.db` e aplica numa transação; os gatilhos de PR viram eventos
//! do hub com `uid` determinístico, deduplicados com os que os ambientes
//! enviam.
//!
//! O token de cada projeto vem da conexão `github` dele (#275): a
//! referenciada ou a padrão ([`provider::github_connection`]), resolvida
//! pelo resolvedor de credencial do hub ([`CredentialResolver`]), com cache
//! por projeto e descarte no `401`. A fonte `secret` lê o store de secrets do
//! hub no escopo do projeto (o do projeto sobrepõe o global, #279). Sem
//! conexão GitHub no hub, vale o `gh auth token`.

use ct_core::now_ms;
use ct_core::provider::{self, CredentialSource};
use ct_gh::deliveries;
use ct_gh::sync::{fetch, SyncInput};
use ct_gh::{GhClient, GhError, TokenProvider};
use ct_hub_store::{HubProject, SharedHub};
use ct_proc::resolver::{Ask, CredentialResolver};
use ct_proc::CREDENTIAL_DEADLINE;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// `id`, `owner` e `repo` que o GitHub dá hoje a `slug` (`owner/repo`),
/// seguindo o redirecionamento de um nome antigo (#423).
fn repo_identity(client: &GhClient, slug: &str) -> Result<(i64, String, String), String> {
    let v = client
        .get_json(&format!("/repos/{slug}"))
        .map_err(|e| format!("não foi possível ler {slug} no GitHub: {e}"))?
        .ok_or_else(|| {
            format!("repositório {slug} não encontrado ou inacessível com o token do projeto")
        })?;
    let text = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
    match (
        v.get("id").and_then(Value::as_i64),
        text("/owner/login"),
        text("/name"),
    ) {
        (Some(id), Some(owner), Some(repo)) => Ok((id, owner, repo)),
        _ => Err(format!("resposta inesperada do GitHub para {slug}")),
    }
}

/// Teto do backoff entre ciclos com falha.
pub const MAX_BACKOFF: Duration = Duration::from_secs(15 * 60);

/// Resultado do sync de um projeto.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(rename = "HubProjectSync"))]
pub struct ProjectSync {
    pub project_id: i64,
    pub ok: bool,
    pub error: Option<String>,
    pub issues: usize,
    pub prs: usize,
    pub status_changes: usize,
    /// O projeto mudou de `rev` (excluído, recadastrado ou editado)
    /// durante a busca: nada foi aplicado. Fica fora do resultado.
    #[serde(skip)]
    pub skipped: bool,
}

/// Busca de um secret do hub: o escopo (`owner/repo`; `None` = só os
/// globais) e o nome.
pub type HubSecretLookup = Arc<dyn Fn(Option<&str>, &str) -> Option<String> + Send + Sync>;

pub struct HubGithub {
    hub: SharedHub,
    client: GhClient,
    /// Tokens das conexões GitHub dos projetos, em cache (#275).
    resolver: Arc<CredentialResolver>,
    /// Store de secrets do hub, para a fonte `secret`; `None` = sem store.
    secrets: Option<HubSecretLookup>,
    /// Identidade do hub nos eventos gerados aqui.
    hub_id: String,
    events: broadcast::Sender<Value>,
    /// Projetos cujo repositório mudou de nome ou de dono no GitHub (#423):
    /// `project_id` → (`owner`, `repo`) de hoje, visto no último sync.
    moved: Mutex<HashMap<i64, (String, String)>>,
    /// Uma sincronização por vez em cada projeto: o pedido de um projeto
    /// (#422) não espera o ciclo periódico passar pelos outros.
    running: Mutex<HashMap<i64, Arc<Mutex<()>>>>,
    /// Projetos que falharam no ciclo periódico (#422): cada um espera o
    /// próprio backoff.
    backoff: Mutex<HashMap<i64, Backoff>>,
    /// Uma decisão de ideia por vez (#128).
    deciding: Mutex<()>,
}

/// Falhas seguidas de um projeto no ciclo periódico.
struct Backoff {
    failures: u32,
    /// Antes disso, o ciclo pula o projeto.
    retry_at: Instant,
}

impl HubGithub {
    pub fn new(
        hub: SharedHub,
        client: GhClient,
        hub_id: &str,
        events: broadcast::Sender<Value>,
    ) -> Self {
        HubGithub {
            hub,
            client,
            resolver: Arc::new(CredentialResolver::new()),
            secrets: None,
            hub_id: hub_id.to_string(),
            events,
            moved: Mutex::new(HashMap::new()),
            running: Mutex::default(),
            backoff: Mutex::default(),
            deciding: Mutex::default(),
        }
    }

    /// Com o store de secrets do hub, para a fonte `secret` das conexões.
    pub fn with_secrets(mut self, secrets: Arc<crate::secrets::HubSecrets>) -> Self {
        self.secrets = Some(Arc::new(move |scope, name| {
            secrets
                .resolve(scope)
                .get(name)
                .map(|e| e.value.expose().to_string())
        }));
        self
    }

    /// Com outra busca de secrets (testes).
    pub fn with_secret_lookup(mut self, lookup: HubSecretLookup) -> Self {
        self.secrets = Some(lookup);
        self
    }

    pub(crate) fn hub(&self) -> &SharedHub {
        &self.hub
    }

    /// Segura a vez de decidir uma ideia (#128).
    pub(crate) fn deciding(&self) -> std::sync::MutexGuard<'_, ()> {
        self.deciding.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Cliente base do GitHub (a API e o `gh` configurados). O token de um
    /// projeto sai de [`Self::client_for`].
    pub fn client(&self) -> &GhClient {
        &self.client
    }

    /// Cliente com o token do projeto (#275): a conexão GitHub dele (ou a
    /// padrão), com os secrets do projeto.
    pub fn client_for(&self, project: &HubProject) -> GhClient {
        self.client_with(
            format!("github:{}", project.id),
            ct_core::github_connection(&project.tracker, &project.forge),
            Some(format!("{}/{}", project.gh_owner, project.gh_repo)),
        )
    }

    /// Cliente de um projeto ainda sem cadastro (a validação do
    /// `hub.projects.add`): a conexão `connection` (ou a padrão), com os
    /// secrets globais.
    pub fn client_for_new(&self, connection: Option<i64>) -> GhClient {
        let key = match connection {
            Some(id) => format!("github:novo:{id}"),
            None => "github:novo".to_string(),
        };
        self.client_with(key, connection, None)
    }

    fn client_with(&self, key: String, connection: Option<i64>, scope: Option<String>) -> GhClient {
        let cfg = self.client.config();
        self.client.with_provider(Arc::new(HubToken {
            hub: self.hub.clone(),
            resolver: Arc::clone(&self.resolver),
            secrets: self.secrets.clone(),
            key,
            connection,
            scope,
            cli: cfg.cli_cmd(),
            deadline: cfg.token_timeout.max(CREDENTIAL_DEADLINE),
        }))
    }

    /// Valida com o token do GitHub que `owner/repo` existe e é acessível.
    /// Devolve `owner` e `repo` com a caixa do GitHub. Síncrono.
    pub fn validate_repo(
        &self,
        client: &GhClient,
        owner: &str,
        repo: &str,
    ) -> Result<(String, String), String> {
        let v = client
            .get_json(&format!("/repos/{owner}/{repo}"))
            .map_err(|e| format!("não foi possível validar {owner}/{repo} no GitHub: {e}"))?
            .ok_or_else(|| {
                format!(
                    "repositório {owner}/{repo} não encontrado ou inacessível com o token do \
                     GitHub do hub"
                )
            })?;
        let canon_owner = v
            .pointer("/owner/login")
            .and_then(Value::as_str)
            .unwrap_or(owner);
        let canon_repo = v.get("name").and_then(Value::as_str).unwrap_or(repo);
        Ok((canon_owner.to_string(), canon_repo.to_string()))
    }

    /// Confere que `new_owner/new_repo` é o repositório do projeto com outro
    /// nome (#423): o nome do cadastro redireciona para o mesmo `id`. Devolve
    /// o `owner` e o `repo` de hoje no GitHub. Síncrono.
    pub fn same_repo(
        &self,
        project: &HubProject,
        new_owner: &str,
        new_repo: &str,
    ) -> Result<(String, String), String> {
        let client = self.client_for(project);
        let old = format!("{}/{}", project.gh_owner, project.gh_repo);
        let (new_id, owner, repo) = repo_identity(&client, &format!("{new_owner}/{new_repo}"))?;
        if owner == project.gh_owner && repo == project.gh_repo {
            return Err(format!(
                "no GitHub, o repositório ainda se chama {old}: renomeie ou transfira lá antes"
            ));
        }
        let (old_id, ..) = repo_identity(&client, &old)?;
        if old_id != new_id {
            return Err(format!(
                "{owner}/{repo} não é o repositório deste projeto: {old} não redireciona para ele \
                 no GitHub"
            ));
        }
        Ok((owner, repo))
    }

    /// Nome de hoje do repositório do projeto, se o último sync viu que ele
    /// mudou (#423).
    pub fn moved_to(&self, project: &HubProject) -> Option<(String, String)> {
        self.moved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&project.id)
            .filter(|(o, r)| *o != project.gh_owner || *r != project.gh_repo)
            .cloned()
    }

    /// Depois da busca de um projeto: anota (ou limpa) o nome de hoje do
    /// repositório. Sem conseguir lê-lo, fica o que já se sabia.
    fn note_moved(&self, client: &GhClient, project: &HubProject, fetched: bool) {
        let (o, r) = (&project.gh_owner, &project.gh_repo);
        let found = if client.take_moved(o, r) {
            let now = repo_identity(client, &format!("{o}/{r}"));
            client.take_moved(o, r);
            match now {
                Ok((_, owner, repo)) => Some((owner, repo)),
                Err(e) => {
                    tracing::warn!("github: {o}/{r} mudou de nome ou de dono, mas {e}");
                    return;
                }
            }
        } else if fetched {
            None
        } else {
            return;
        };
        let mut moved = self.moved.lock().unwrap_or_else(|e| e.into_inner());
        match found {
            Some(now) => {
                if moved.insert(project.id, now.clone()).as_ref() != Some(&now) {
                    tracing::warn!("github: {o}/{r} agora é {}/{}", now.0, now.1);
                }
            }
            None => {
                moved.remove(&project.id);
            }
        }
    }

    /// Valida que a branch existe em `owner/repo`. Síncrono.
    pub fn validate_branch(
        &self,
        client: &GhClient,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<(), String> {
        client
            .get_json(&format!(
                "/repos/{owner}/{repo}/branches/{}",
                encode_branch(branch)
            ))
            .map_err(|e| format!("não foi possível validar a branch {branch} no GitHub: {e}"))?
            .map(|_| ())
            .ok_or_else(|| format!("a branch {branch} não existe em {owner}/{repo}"))
    }

    /// Todos os projetos do hub, inclusive os que esperam o backoff. A falha
    /// de um (no GitHub ou no `hub.db`) não impede os outros: fica em
    /// `sync_state.last_error` e no resultado. Síncrono: chame fora do
    /// runtime.
    pub fn sync_all(&self) -> ct_ledger::Result<Vec<ProjectSync>> {
        let ids = self.cycle_projects()?;
        self.sync_projects(ids)
    }

    /// Um ciclo periódico: como o [`Self::sync_all`], mas pula o projeto que
    /// ainda espera o backoff das próprias falhas (#422). Síncrono: chame
    /// fora do runtime.
    pub fn sync_due(&self, interval: Duration) -> ct_ledger::Result<Vec<ProjectSync>> {
        let mut ids = self.cycle_projects()?;
        {
            let mut b = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
            b.retain(|id, _| ids.contains(id));
            let now = Instant::now();
            ids.retain(|id| b.get(id).is_none_or(|x| x.retry_at <= now));
        }
        let mut out = Vec::new();
        for id in ids {
            let Some(r) = self.sync_locked(id) else {
                continue;
            };
            if !r.ok {
                let mut b = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
                let failures = b.get(&id).map_or(0, |x| x.failures).saturating_add(1);
                let retry_at = Instant::now() + next_delay(interval, failures);
                b.insert(id, Backoff { failures, retry_at });
            }
            out.push(r);
        }
        Ok(out)
    }

    /// Início de um ciclo: vence as propostas antigas e lista os projetos.
    fn cycle_projects(&self) -> ct_ledger::Result<Vec<i64>> {
        // Propostas pendentes há mais de 14 dias viram obsoletas (spec do
        // gestor §8.3), no mesmo ciclo periódico.
        if self.hub.lock().expire_proposals(ct_core::now_ms())? > 0 {
            let _ = self
                .events
                .send(json!({ "event": "hub.proposals.changed", "data": {} }));
        }
        // Projeto Jira não é sincronizado pelo hub: o espelho vem do
        // ambiente de sync (spec do Jira e GitLab §5.2).
        Ok(self
            .hub
            .lock()
            .list_projects()?
            .iter()
            .filter(|p| p.tracker.kind() == ct_core::TrackerKind::Github)
            .map(|p| p.id)
            .collect())
    }

    /// Um projeto: lê com lock curto, busca sem ele e aplica só se o
    /// projeto não mudou de `rev` nesse meio-tempo (excluído, recadastrado
    /// ou editado); senão descarta o resultado (`skipped`), e o próximo
    /// ciclo busca de novo.
    fn sync_one(&self, project_id: i64) -> ct_ledger::Result<ProjectSync> {
        let skipped = ProjectSync {
            project_id,
            ok: true,
            skipped: true,
            ..ProjectSync::default()
        };
        let (rev, input, project) = {
            let h = self.hub.lock();
            let Some(rev) = h.live_project_rev(project_id)? else {
                return Ok(skipped);
            };
            (
                rev,
                ct_hub_store::sync_input_from_hub(&h, project_id, now_ms())?,
                h.list_projects()?
                    .into_iter()
                    .find(|p| p.id == project_id)
                    .ok_or_else(|| {
                        ct_ledger::LedgerError::NotFound("project", project_id.to_string())
                    })?,
            )
        };
        // O token sai da conexão do projeto, sem o lock do `hub.db`.
        let client = self.client_for(&project);
        // O login do token é o "eu" do projeto (#149); sem ele, fica o
        // último conhecido.
        let fetched = fetch(&client, &input).map(|mut s| {
            s.me = client.login().ok();
            s
        });
        self.note_moved(&client, &project, fetched.is_ok());
        let h = self.hub.lock();
        if h.live_project_rev(project_id)? != Some(rev) {
            tracing::info!(
                "github: projeto {project_id} mudou durante o sync; fica para o próximo ciclo"
            );
            return Ok(skipped);
        }
        let result = match fetched {
            Ok(snap) => {
                // PRs abertos e checks antes e depois: mudou, a Sala de
                // controle relê (#354).
                let before = h.control_room_pr_stamp(project_id)?;
                let applied = h.apply_github(&snap, &self.hub_id)?;
                if h.control_room_pr_stamp(project_id)? != before {
                    let _ = self.events.send(crate::control_room_push(Some(project_id)));
                }
                for g in &applied.removed {
                    tracing::warn!("github: projeto {project_id}: {g}, removida do espelho");
                }
                ProjectSync {
                    project_id,
                    ok: true,
                    issues: applied.issues,
                    prs: applied.prs,
                    status_changes: applied.status_changes.len(),
                    ..ProjectSync::default()
                }
            }
            Err(e) => {
                let msg = e.to_string();
                h.record_sync_error(project_id, &msg)?;
                ProjectSync {
                    project_id,
                    ok: false,
                    error: Some(msg),
                    ..ProjectSync::default()
                }
            }
        };
        drop(h);
        if result.ok {
            self.sync_reviews(&client, project_id, rev, &input)?;
            self.sync_files(&client, &project, rev)?;
            self.sync_deliveries(&client, project_id, rev)?;
            self.sync_ideas(&client, &project, rev)?;
        }
        Ok(result)
    }

    /// Uma rodada da consulta dirigida aos PRs em revisão da execução de
    /// épico ([`crate::epic_run::watch`], #403): sem execução ativa com PR
    /// aberto na `wip`, nenhuma consulta. Cada projeto com PR que deixou de
    /// estar aberto passa pelo sync completo (um por vez em cada projeto).
    /// Síncrono: chame fora do runtime.
    pub fn watch_once(
        &self,
        etags: &mut crate::epic_run::watch::Etags,
    ) -> ct_ledger::Result<Vec<ProjectSync>> {
        use crate::epic_run::watch;
        let (targets, projects) = {
            let h = self.hub.lock();
            let targets = watch::targets(&h)?;
            if targets.is_empty() {
                etags.clear();
                return Ok(Vec::new());
            }
            (targets, h.list_projects()?)
        };
        let changed = watch::poll(
            &targets,
            |id| {
                projects
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| self.client_for(p))
            },
            etags,
        );
        self.sync_projects(changed)
    }

    /// O `gh pr merge` que uma sessão acabou de rodar (#399): os projetos
    /// GitHub `owner/repo` (minúsculas, como `project_key`) passam pelo sync
    /// completo já, sem esperar a consulta dirigida nem o periódico.
    /// Síncrono: chame fora do runtime.
    pub fn merge_seen(&self, keys: &[String]) -> ct_ledger::Result<Vec<ProjectSync>> {
        let ids: Vec<i64> = self
            .hub
            .lock()
            .list_projects()?
            .into_iter()
            .filter(|p| p.tracker.kind() == ct_core::TrackerKind::Github)
            .filter(|p| keys.contains(&ct_ledger::project_key(&p.gh_owner, &p.gh_repo)))
            .map(|p| p.id)
            .collect();
        self.sync_projects(ids)
    }

    /// "Sincronizar este projeto" (#422): o sync completo de um projeto
    /// GitHub, já, sem olhar o backoff. Se o cadastro muda durante a busca,
    /// busca de novo. A falha vem em `ok` e `error`. Síncrono: chame fora do
    /// runtime.
    pub fn sync_now(&self, project_id: i64) -> ProjectSync {
        if let Err(e) = self.hub.lock().refresh_ideas(project_id) {
            tracing::warn!("github: projeto {project_id}: ideias: {e}");
        }
        for _ in 0..3 {
            if let Some(r) = self.sync_locked(project_id) {
                return r;
            }
        }
        ProjectSync {
            project_id,
            error: Some("o cadastro do projeto mudou durante a busca; tente de novo".into()),
            ..ProjectSync::default()
        }
    }

    /// O sync completo de cada projeto.
    pub(crate) fn sync_projects(
        &self,
        ids: impl IntoIterator<Item = i64>,
    ) -> ct_ledger::Result<Vec<ProjectSync>> {
        Ok(ids
            .into_iter()
            .filter_map(|id| self.sync_locked(id))
            .collect())
    }

    /// O sync completo de um projeto, um por vez nele, com o aviso à UI.
    /// `None` = descartado (`skipped`). O sucesso, de qualquer caminho, zera
    /// o backoff do projeto.
    fn sync_locked(&self, project_id: i64) -> Option<ProjectSync> {
        let lock = Arc::clone(
            self.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(project_id)
                .or_default(),
        );
        let _one = lock.lock().unwrap_or_else(|e| e.into_inner());
        let r = self.sync_one(project_id).unwrap_or_else(|e| ProjectSync {
            project_id,
            ok: false,
            error: Some(e.to_string()),
            ..ProjectSync::default()
        });
        if r.skipped {
            return None;
        }
        if r.ok {
            self.backoff
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&project_id);
        }
        // Sem UI conectada não há receptor: tudo bem.
        let _ = self.events.send(json!({
            "event": "hub_sync_status",
            "data": { "project_id": project_id, "ok": r.ok, "error": r.error },
        }));
        Some(r)
    }

    /// Última release e entregas na base sem release (#355), depois do
    /// espelho aplicado: duas consultas condicionais por projeto (em `304`
    /// quando nada mudou), sem o lock do `hub.db` durante a rede, e aplicado
    /// só se o projeto não mudou de `rev`. Como as reviews, a falha no
    /// GitHub não derruba o sync: fica no log, e o próximo ciclo tenta de
    /// novo; o que está gravado continua valendo. Projeto que não é GitHub +
    /// GitHub não é lido.
    fn sync_deliveries(
        &self,
        client: &GhClient,
        project_id: i64,
        rev: i64,
    ) -> ct_ledger::Result<()> {
        let Some(input) = self.hub.lock().deliveries_input(project_id, now_ms())? else {
            return Ok(());
        };
        match deliveries::fetch(client, &input) {
            Ok(None) => {}
            Ok(Some(snap)) => {
                let h = self.hub.lock();
                if h.live_project_rev(project_id)? == Some(rev) {
                    h.apply_deliveries(&snap)?;
                    // Só chega aqui com leitura nova (sem `304`): a Sala de
                    // controle relê a release e as entregas (#355).
                    drop(h);
                    let _ = self.events.send(crate::control_room_push(Some(project_id)));
                }
            }
            Err(e) => {
                tracing::warn!("github: projeto {project_id}: release e entregas não lidas: {e}");
            }
        }
        Ok(())
    }

    /// Ideias das Discussions (#128), a cada 10 minutos por projeto, sem o
    /// lock durante a rede. A falha não derruba o sync: aparece em Hub ›
    /// Propostas.
    fn sync_ideas(
        &self,
        client: &GhClient,
        project: &HubProject,
        rev: i64,
    ) -> ct_ledger::Result<()> {
        if !self.hub.lock().ideas_due(project, now_ms())? {
            return Ok(());
        }
        let read = ct_gh::ideas::fetch(client, &project.gh_owner, &project.gh_repo)
            .map_err(|e| e.to_string());
        let h = self.hub.lock();
        if h.live_project_rev(project.id)? == Some(rev)
            && h.apply_ideas(project.id, &read, now_ms())?
        {
            drop(h);
            let _ = self
                .events
                .send(json!({ "event": "hub.proposals.changed", "data": {} }));
        }
        Ok(())
    }

    /// Arquivos dos PRs dos work items (#127), para o aviso de caminhos
    /// sensíveis, com as mesmas regras das reviews: só os PRs que mudaram,
    /// sem o lock durante a rede, e a falha fica no log. Projeto sem lista
    /// não faz chamada nenhuma.
    fn sync_files(
        &self,
        client: &GhClient,
        project: &HubProject,
        rev: i64,
    ) -> ct_ledger::Result<()> {
        let targets = self.hub.lock().pr_files_targets(project, now_ms())?;
        if targets.is_empty() {
            return Ok(());
        }
        let (got, err) =
            ct_gh::files::fetch_files(client, &project.gh_owner, &project.gh_repo, &targets);
        if let Some(e) = err {
            tracing::warn!(
                "github: projeto {}: arquivos dos PRs não lidos: {e}",
                project.id
            );
        }
        if got.is_empty() {
            return Ok(());
        }
        let h = self.hub.lock();
        if h.live_project_rev(project.id)? == Some(rev) {
            h.apply_pr_files(project.id, &got)?;
            drop(h);
            // A UI relê o `hub.prs.sensitive` neste push.
            let _ = self.events.send(crate::control_room_push(Some(project.id)));
        }
        Ok(())
    }

    /// Feedback de review dos PRs abertos dos work items (#130), depois do
    /// espelho aplicado: só os PRs que mudaram (`updated_at`) desde a última
    /// leitura, sem o lock do `hub.db` durante a rede, e aplicado só se o
    /// projeto não mudou de `rev`. A falha no GitHub não derruba o sync:
    /// fica no log, e o que faltou é lido no próximo ciclo.
    fn sync_reviews(
        &self,
        client: &GhClient,
        project_id: i64,
        rev: i64,
        input: &SyncInput,
    ) -> ct_ledger::Result<()> {
        let targets = self.hub.lock().pr_review_targets(project_id)?;
        if targets.is_empty() {
            return Ok(());
        }
        let (o, r) = (&input.project.gh_owner, &input.project.gh_repo);
        let (got, err) = ct_gh::reviews::fetch_reviews(client, o, r, &targets);
        if let Some(e) = err {
            tracing::warn!("github: projeto {project_id}: reviews dos PRs não lidas: {e}");
        }
        let h = self.hub.lock();
        if h.live_project_rev(project_id)? == Some(rev) {
            h.apply_pr_reviews(project_id, &got)?;
        }
        Ok(())
    }
}

/// Token do GitHub pelo resolvedor do hub (#275): a fonte da conexão é lida
/// do `hub.db` a cada pedido (lock curto), e o resolvedor só roda a fonte de
/// novo quando ela muda ou depois de um `401`.
struct HubToken {
    hub: SharedHub,
    resolver: Arc<CredentialResolver>,
    secrets: Option<HubSecretLookup>,
    key: String,
    connection: Option<i64>,
    /// Escopo dos secrets (`owner/repo`); `None` = só os globais.
    scope: Option<String>,
    cli: String,
    deadline: Duration,
}

impl HubToken {
    /// Fonte da conexão GitHub (a referenciada ou a padrão) e o nome dela,
    /// para as mensagens; sem conexão, o `gh auth token`.
    fn source(&self) -> Result<(CredentialSource, Option<String>), GhError> {
        let conns = self
            .hub
            .lock()
            .list_connections()
            .map_err(|e| GhError::Token(format!("conexões do hub ilegíveis: {e}")))?;
        Ok(provider::github_connection(&conns, self.connection)
            .map_or((CredentialSource::Cli, None), |c| {
                (c.credential.clone(), Some(c.name.clone()))
            }))
    }
}

impl TokenProvider for HubToken {
    fn token(&self) -> Result<String, GhError> {
        let (source, name) = self.source()?;
        let lookup = |name: &str| {
            self.secrets
                .as_ref()
                .and_then(|f| f(self.scope.as_deref(), name))
        };
        self.resolver
            .token(Ask {
                key: &self.key,
                what: "GitHub",
                source: &source,
                lookup: &lookup,
                deadline: self.deadline,
                cli: Some(&self.cli),
            })
            .map(|t| t.expose().to_string())
            .map_err(|e| GhError::Token(hub_token_error(name.as_deref(), &e)))
    }

    fn invalidate(&self) {
        self.resolver.invalidate(&self.key);
    }
}

/// Erro do token no hub com o contexto: qual conexão e que quem leu foi o
/// hub (não o ambiente), para o usuário saber onde mexer.
fn hub_token_error(connection: Option<&str>, e: &ct_proc::CredentialError) -> String {
    match connection {
        Some(name) => format!("conexão {name}, lida pelo hub: {e}"),
        None => format!("sem conexão GitHub no hub, lido pelo hub: {e}"),
    }
}

/// Nome da branch no caminho da API: `/` fica (o GitHub aceita), o resto
/// fora de `[A-Za-z0-9-._]` vai em `%XX`.
pub fn encode_branch(b: &str) -> String {
    b.bytes()
        .map(|c| match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'/' => {
                (c as char).to_string()
            }
            c => format!("%{c:02X}"),
        })
        .collect()
}

/// O resultado pede um ciclo do motor da execução de épico: PR aplicado ou
/// work item que mudou de status (#341).
pub fn wakes_epic_runs(r: &[ProjectSync]) -> bool {
    r.iter()
        .any(|p| p.ok && (p.prs > 0 || p.status_changes > 0))
}

/// Espera até a próxima tentativa: `interval` dobrando a cada falha seguida,
/// até `MAX_BACKOFF` (ou `interval`, se for maior).
pub fn next_delay(interval: Duration, failures: u32) -> Duration {
    let cap = MAX_BACKOFF.max(interval);
    interval
        .checked_mul(1u32 << failures.min(16))
        .unwrap_or(cap)
        .min(cap)
}

/// Sync logo após o boot e depois a cada `interval`. O projeto que falha
/// espera o próprio backoff, sem atrasar os outros (#422); o ciclo inteiro
/// só atrasa quando nem a lista de projetos foi lida. `after` recebe o resultado de cada ciclo bem
/// lido (o motor da execução de épico acorda com PR novo ou mesclado, #341).
pub fn spawn_periodic(
    sync: Arc<HubGithub>,
    interval: Duration,
    after: impl Fn(&[ProjectSync]) + Send + 'static,
) {
    tokio::spawn(async move {
        let mut failures = 0u32;
        loop {
            let s = Arc::clone(&sync);
            let ok = match tokio::task::spawn_blocking(move || s.sync_due(interval)).await {
                Ok(Ok(r)) => {
                    after(&r);
                    let changes: usize = r.iter().map(|p| p.status_changes).sum();
                    if changes > 0 {
                        tracing::info!("github: {changes} work item(s) mudaram de status");
                    }
                    for p in r.iter().filter(|p| !p.ok) {
                        tracing::warn!(
                            "github: projeto {} falhou: {}",
                            p.project_id,
                            p.error.as_deref().unwrap_or("")
                        );
                    }
                    true
                }
                Ok(Err(e)) => {
                    tracing::warn!("github: sync falhou: {e}");
                    false
                }
                Err(e) => {
                    tracing::warn!("github: sync falhou: {e}");
                    false
                }
            };
            failures = if ok { 0 } else { failures.saturating_add(1) };
            tokio::time::sleep(next_delay(interval, failures)).await;
        }
    });
}

/// A consulta dirigida (#403) a cada `interval`, com os ETags em memória.
/// `after` recebe o resultado dos syncs que ela disparou (o motor da
/// execução de épico acorda).
pub fn spawn_watch(
    sync: Arc<HubGithub>,
    interval: Duration,
    after: impl Fn(&[ProjectSync]) + Send + 'static,
) {
    tokio::spawn(async move {
        let etags = Arc::new(Mutex::new(crate::epic_run::watch::Etags::new()));
        loop {
            tokio::time::sleep(interval).await;
            let s = Arc::clone(&sync);
            let e = Arc::clone(&etags);
            let r = tokio::task::spawn_blocking(move || {
                let mut e = e.lock().unwrap_or_else(|x| x.into_inner());
                s.watch_once(&mut e)
            })
            .await;
            match r {
                Ok(Ok(r)) if !r.is_empty() => after(&r),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!("github: consulta aos PRs da execução de épico: {e}"),
                Err(e) => tracing::warn!("github: consulta aos PRs da execução de épico: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_core::{WorkItemKind, WorkItemStatus};
    use ct_gh::fake::{fake_gh, FakeGitHub};
    use ct_gh::sync::{closed_since, issues_path, pull_path, pulls_path, sub_issues_path};
    use ct_gh::GhConfig;
    use ct_hub_store::{Hub, NewHubProject};
    use ct_ledger::{Ledger, NewProject};

    /// Hub com `owner/repo` cadastrado.
    fn hub_com(owner: &str, repo: &str) -> SharedHub {
        let hub = Hub::open_in_memory().unwrap();
        hub.add_project(&NewHubProject {
            owner: owner.into(),
            repo: repo.into(),
            name: repo.into(),
            base_branch: "develop".into(),
            protected_branches: vec![],
        })
        .unwrap();
        SharedHub::new(hub)
    }

    fn pr(n: i64, head: &str) -> Value {
        json!({ "number": n, "state": "open", "merged_at": null,
                "head": { "ref": head }, "base": { "ref": "develop" },
                "html_url": format!("https://github.com/x/pull/{n}"),
                "updated_at": "2026-10-15T11:00:00Z" })
    }

    /// O hub sincroniza um projeto que não tem clone em lugar nenhum desta
    /// máquina: só o que um ambiente enviou.
    #[test]
    fn hub_sincroniza_projeto_sem_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("central", "so-no-hub");
        gh.set(
            "/repos/central/so-no-hub",
            json!({ "has_discussions": false }),
        );
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&pulls_path(o, r, "feat/5-x"), json!([pr(40, "feat/5-x")]));
        // A releitura pelo número do PR aberto, com a listagem em `304` (#349).
        gh.set(&pull_path(o, r, 40), pr(40, "feat/5-x"));

        // Um ambiente tem o projeto e envia ao hub.
        let outro = Ledger::open_in_memory().unwrap();
        let p = outro
            .add_project(&NewProject {
                name: "central".into(),
                gh_owner: o.into(),
                gh_repo: r.into(),
                repo_path: "/longe".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        let wi = outro
            .ensure_work_item(p.id, 5, WorkItemKind::Issue)
            .unwrap();
        outro
            .set_work_item_branch(wi.id, "feat/5-x", "/longe/wt")
            .unwrap();
        let hub = hub_com(o, r);
        hub.lock()
            .ingest(
                outro.env_id(),
                "outro",
                &outro.outbox_pending(1000).unwrap(),
            )
            .unwrap();

        let (events, mut rx) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        let res = sync.sync_all().unwrap();
        assert_eq!(res.len(), 1);
        assert!(res[0].ok && res[0].status_changes == 1, "{res:?}");
        let h = hub.lock();
        let w = h.find_work_item(o, r, 5).unwrap().unwrap();
        assert_eq!(w.status, WorkItemStatus::EmRevisao);
        assert_eq!(h.prs_for_work_item(w.id).unwrap()[0].number, 40);
        let pid = h.find_project(o, r).unwrap().unwrap().id;
        drop(h);
        // PR novo no espelho: a Sala de controle relê (#354), antes do status.
        let ev = rx.try_recv().unwrap();
        assert_eq!(ev["event"], crate::CONTROL_ROOM_PUSH);
        assert_eq!(ev["data"]["project_id"], pid);
        let ev = rx.try_recv().unwrap();
        assert_eq!(ev["event"], "hub_sync_status");
        assert_eq!(ev["data"]["ok"], true);
        // Rodada sem mudança nos PRs abertos: só o status.
        assert!(sync.sync_all().unwrap()[0].ok);
        let ev = rx.try_recv().unwrap();
        assert_eq!(ev["event"], "hub_sync_status");
        assert!(rx.try_recv().is_err());
    }

    /// #403: sem execução ativa, a consulta dirigida não chama o GitHub;
    /// com ela, o PR aberto na `wip` é relido pelo número (`304` sem
    /// mudança) e o merge dispara o sync do projeto, que grava o PR
    /// mesclado no espelho.
    #[test]
    fn consulta_dirigida_aos_prs_da_execucao_de_epico() {
        use crate::epic_run::watch::tests::{hub_with, start_run};
        use ct_core::PrState;
        use ct_gh::sync::pulls_base_path;
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (h, pid) = hub_with(&[(21, "wip/10-x", PrState::Open)]);
        let hub = SharedHub::new(h);
        let (events, _rx) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        let mut etags = crate::epic_run::watch::Etags::new();
        assert!(sync.watch_once(&mut etags).unwrap().is_empty());
        assert!(gh.requests().is_empty());

        start_run(&hub.lock(), pid);
        let (o, r) = ("acme", "acme-web");
        let open = json!({ "number": 21, "state": "open", "merged_at": null,
                "head": { "ref": "feat/11" }, "base": { "ref": "wip/10-x" },
                "html_url": "https://github.com/x/pull/21",
                "updated_at": "2026-12-01T10:00:00Z" });
        gh.set(&pull_path(o, r, 21), open.clone());
        assert!(sync.watch_once(&mut etags).unwrap().is_empty());
        assert!(sync.watch_once(&mut etags).unwrap().is_empty());
        assert_eq!(
            gh.requests()
                .iter()
                .filter(|(p, inm)| p == &pull_path(o, r, 21) && inm.is_some())
                .count(),
            1
        );

        // Merge na `wip`: o sync completo do projeto aplica.
        let mut merged = open.clone();
        merged["state"] = json!("closed");
        merged["merged_at"] = json!("2026-12-01T10:05:00Z");
        merged["updated_at"] = json!("2026-12-01T10:05:00Z");
        gh.set(&pull_path(o, r, 21), merged.clone());
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&pulls_path(o, r, "feat/11"), json!([merged.clone()]));
        gh.set(&pulls_path(o, r, "wip/10-x"), json!([]));
        gh.set(&pulls_base_path(o, r, "wip/10-x"), json!([merged]));
        let res = sync.watch_once(&mut etags).unwrap();
        assert_eq!(res.len(), 1, "{res:?}");
        assert!(res[0].ok && res[0].prs > 0, "{res:?}");
        let h = hub.lock();
        let wi = h.find_work_item(o, r, 11).unwrap().unwrap();
        let prs = h.prs_for_work_item(wi.id).unwrap();
        assert_eq!(prs[0].state, PrState::Merged);
        assert!(h.open_prs(pid).unwrap().is_empty());
        drop(h);
        // Fora dos alvos: nenhuma consulta a mais.
        gh.clear_requests();
        assert!(sync.watch_once(&mut etags).unwrap().is_empty());
        assert!(gh.requests().is_empty());
    }

    /// #399: o evento `pr_merge_seen` de um ambiente aponta o projeto na
    /// ingestão, e o hub relê os PRs dele na hora (sync completo).
    #[test]
    fn merge_visto_pela_sessao_rele_o_projeto() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        let amb = Ledger::open_in_memory().unwrap();
        let p = amb
            .add_project(&NewProject {
                name: "acme-web".into(),
                gh_owner: o.into(),
                gh_repo: r.into(),
                repo_path: "/longe".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        let wi = amb.ensure_work_item(p.id, 5, WorkItemKind::Issue).unwrap();
        amb.set_work_item_branch(wi.id, "feat/5-x", "/longe/wt")
            .unwrap();
        amb.append_event(ct_ledger::NewEvent {
            project_id: p.id,
            work_item_id: Some(wi.id),
            session_id: None,
            kind: ct_core::guard::PR_MERGE_SEEN_EVENT,
            payload: json!({}),
        })
        .unwrap();
        let hub = hub_com(o, r);
        let got = hub
            .lock()
            .ingest(amb.env_id(), "amb", &amb.outbox_pending(1000).unwrap())
            .unwrap();
        assert_eq!(got.pr_merges_seen, vec!["acme/acme-web".to_string()]);

        let mut merged = pr(40, "feat/5-x");
        merged["state"] = json!("closed");
        merged["merged_at"] = json!("2026-10-15T11:00:00Z");
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&pulls_path(o, r, "feat/5-x"), json!([merged]));
        let (events, _rx) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        // Projeto que não existe no hub: nada.
        assert!(sync.merge_seen(&["outro/repo".into()]).unwrap().is_empty());
        let res = sync.merge_seen(&got.pr_merges_seen).unwrap();
        assert_eq!(res.len(), 1);
        assert!(res[0].ok && res[0].prs == 1, "{res:?}");
        let h = hub.lock();
        let w = h.find_work_item(o, r, 5).unwrap().unwrap();
        assert_eq!(
            h.prs_for_work_item(w.id).unwrap()[0].state,
            ct_core::PrState::Merged
        );
    }

    /// #355: o sync do hub guarda a última release e os PRs mesclados na base
    /// depois dela; com tudo igual, só as duas consultas condicionais (em
    /// `304`); a release publicada zera a contagem no ciclo seguinte, mesmo
    /// com o back-merge `main → develop` mesclado depois da publicação.
    #[test]
    fn hub_guarda_release_e_entregas_sem_release() {
        use ct_gh::deliveries::{merged_pulls_path, releases_path};
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        let release = |tag: &str, at: &str| {
            json!({ "tag_name": tag, "name": tag, "draft": false, "prerelease": false,
                    "published_at": at,
                    "html_url": format!("https://github.com/acme/acme-web/releases/tag/{tag}") })
        };
        let merged = |n: i64, at: &str, head: &str| {
            json!({ "number": n, "title": format!("Entrega {n}"), "merged_at": at,
                    "updated_at": at,
                    "head": { "ref": head, "repo": { "full_name": "acme/acme-web" } },
                    "base": { "ref": "develop" } })
        };
        gh.set(
            &releases_path(o, r),
            json!([release("v1.0.0", "2026-10-10T10:00:00Z")]),
        );
        let pulls = merged_pulls_path(o, r, "develop");
        gh.set(
            &pulls,
            json!([
                merged(12, "2026-10-14T10:00:00Z", "feat/12-b"),
                merged(11, "2026-10-12T10:00:00Z", "feat/11-a"),
                merged(10, "2026-10-09T10:00:00Z", "feat/10-velha"),
            ]),
        );

        let hub = hub_com(o, r);
        let (events, _rx) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        assert!(sync.sync_all().unwrap()[0].ok);
        let v = hub.lock().project_releases().unwrap().remove(0);
        assert_eq!(v.release.as_ref().unwrap().tag, "v1.0.0");
        let numbers: Vec<_> = v.deliveries.iter().map(|d| d.number).collect();
        assert_eq!(numbers, [12, 11]);

        // Nada mudou: as duas consultas saem com ETag, e nada é regravado.
        let before = gh.requests().len();
        assert!(sync.sync_all().unwrap()[0].ok);
        let new: Vec<_> = gh.requests().split_off(before);
        let ours: Vec<_> = new
            .iter()
            .filter(|(p, _)| *p == releases_path(o, r) || *p == pulls)
            .collect();
        assert_eq!(ours.len(), 2, "{new:?}");
        assert!(ours.iter().all(|(_, etag)| etag.is_some()), "{ours:?}");
        assert_eq!(hub.lock().project_releases().unwrap().remove(0), v);

        // A release em andamento é publicada; o back-merge entra depois.
        gh.set(
            &releases_path(o, r),
            json!([
                release("v1.1.0", "2026-10-16T10:00:00Z"),
                release("v1.0.0", "2026-10-10T10:00:00Z"),
            ]),
        );
        gh.set(
            &pulls,
            json!([
                merged(13, "2026-10-16T12:00:00Z", "main"),
                merged(12, "2026-10-14T10:00:00Z", "feat/12-b"),
                merged(11, "2026-10-12T10:00:00Z", "feat/11-a"),
            ]),
        );
        assert!(sync.sync_all().unwrap()[0].ok);
        let v = hub.lock().project_releases().unwrap().remove(0);
        assert_eq!(v.release.unwrap().tag, "v1.1.0");
        assert_eq!(v.unreleased, 0);
    }

    /// Falha ao ler a release não derruba o sync do projeto nem apaga o que
    /// estava gravado.
    #[test]
    fn falha_na_release_nao_derruba_o_sync() {
        use ct_gh::deliveries::releases_path;
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.fail_next(&releases_path(o, r), 500, &[]);
        let hub = hub_com(o, r);
        let (events, _rx) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        let res = sync.sync_all().unwrap();
        assert!(res[0].ok, "{res:?}");
        let v = hub.lock().project_releases().unwrap().remove(0);
        assert!(!v.synced);
    }

    /// Thread de review no formato do GraphQL, montada à mão.
    fn thread(id: &str, resolved: bool, path: &str, line: i64, login: &str, assoc: &str) -> Value {
        json!({
            "id": id, "isResolved": resolved, "isOutdated": false,
            "path": path, "line": line, "originalLine": line,
            "comments": { "totalCount": 1, "nodes": [{
                "author": { "login": login }, "authorAssociation": assoc,
                "body": format!("ajuste em {path}"),
                "url": format!("https://github.com/acme/acme-web/pull/40#discussion_{id}"),
                "createdAt": "2026-10-15T10:00:00Z",
            }]},
        })
    }

    /// #130: o sync do hub lê as threads não resolvidas do PR aberto do work
    /// item e só relê quando o `updated_at` do PR muda.
    #[test]
    fn threads_de_review_do_pr_aberto_no_espelho_do_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&pulls_path(o, r, "feat/5-x"), json!([pr(40, "feat/5-x")]));
        gh.set_graphql(
            json!({ "owner": o, "repo": r, "number": 40 }),
            json!({ "data": { "repository": { "pullRequest": {
                "reviewThreads": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [
                        thread("T1", true, "src/a.rs", 3, "fulano", "MEMBER"),
                        thread("T2", false, "src/b.rs", 12, "beltrano", "NONE"),
                    ],
                },
                "latestOpinionatedReviews": { "nodes": [] },
            }}}}),
        );
        let outro = Ledger::open_in_memory().unwrap();
        let p = outro
            .add_project(&NewProject {
                name: "acme-web".into(),
                gh_owner: o.into(),
                gh_repo: r.into(),
                repo_path: "/longe".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        let wi = outro
            .ensure_work_item(p.id, 5, WorkItemKind::Issue)
            .unwrap();
        outro
            .set_work_item_branch(wi.id, "feat/5-x", "/longe/wt")
            .unwrap();
        let hub = hub_com(o, r);
        hub.lock()
            .ingest(
                outro.env_id(),
                "outro",
                &outro.outbox_pending(1000).unwrap(),
            )
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        assert!(sync.sync_all().unwrap()[0].ok);
        let feedback = |hub: &SharedHub| {
            let h = hub.lock();
            let w = h.find_work_item(o, r, 5).unwrap().unwrap();
            h.pr_feedback_for_work_item(w.id).unwrap()
        };
        let f = feedback(&hub);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].pr.number, 40);
        assert_eq!(f[0].threads.len(), 1, "a resolvida fica de fora");
        let t = &f[0].threads[0];
        assert_eq!((t.path.as_str(), t.line), ("src/b.rs", Some(12)));
        assert!(t.external);
        assert_eq!(gh.graphql_calls().len(), 1);

        // PR sem mudança: nenhuma consulta GraphQL nova.
        assert!(sync.sync_all().unwrap()[0].ok);
        assert_eq!(gh.graphql_calls().len(), 1);

        // O PR mudou (`updated_at`): relê, e a thread resolvida sai.
        let mut novo = pr(40, "feat/5-x");
        novo["updated_at"] = json!("2026-10-15T12:00:00Z");
        gh.set(&pulls_path(o, r, "feat/5-x"), json!([novo]));
        gh.set_graphql(
            json!({ "owner": o, "repo": r, "number": 40 }),
            json!({ "data": { "repository": { "pullRequest": {
                "reviewThreads": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [thread("T2", true, "src/b.rs", 12, "beltrano", "NONE")],
                },
                "latestOpinionatedReviews": { "nodes": [] },
            }}}}),
        );
        assert!(sync.sync_all().unwrap()[0].ok);
        assert_eq!(gh.graphql_calls().len(), 2);
        assert!(feedback(&hub)[0].threads.is_empty());
    }

    /// #127: o PR que altera `.github/workflows/ci.yml` aparece com o aviso;
    /// sem lista, nenhuma chamada aos arquivos do PR.
    #[test]
    fn aviso_de_caminhos_sensiveis() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        let arquivos = ct_gh::files::pr_files_path(o, r, 40);
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&pulls_path(o, r, "feat/5-x"), json!([pr(40, "feat/5-x")]));
        gh.set(&pull_path(o, r, 40), pr(40, "feat/5-x"));
        gh.set(
            &arquivos,
            json!([{ "filename": ".github/workflows/ci.yml" }, { "filename": "src/a.rs" }]),
        );
        let outro = Ledger::open_in_memory().unwrap();
        let p = outro
            .add_project(&NewProject {
                name: r.into(),
                gh_owner: o.into(),
                gh_repo: r.into(),
                repo_path: "/longe".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        let wi = outro
            .ensure_work_item(p.id, 5, WorkItemKind::Issue)
            .unwrap();
        outro
            .set_work_item_branch(wi.id, "feat/5-x", "/longe/wt")
            .unwrap();
        let hub = hub_com(o, r);
        hub.lock()
            .ingest(
                outro.env_id(),
                "outro",
                &outro.outbox_pending(1000).unwrap(),
            )
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        let leituras = || {
            gh.requests()
                .into_iter()
                .filter(|(p, _)| *p == arquivos)
                .map(|(_, etag)| etag.is_some())
                .collect::<Vec<_>>()
        };
        let configurar = |l: &[&str]| {
            hub.lock().update_project(
                o,
                r,
                &ct_hub_store::HubProjectPatch {
                    sensitive_paths: Some(l.iter().map(|s| s.to_string()).collect()),
                    ..Default::default()
                },
            )
        };
        let avisos = || hub.lock().sensitive_prs(now_ms()).unwrap();

        // Sem lista: nenhuma chamada extra.
        assert!(sync.sync_all().unwrap()[0].ok);
        assert!(leituras().is_empty());
        assert!(avisos().is_empty());

        // Lista ligada: até o sync ler, o PR fica pendente.
        assert!(configurar(&["a/*.yml"]).is_err());
        configurar(&[".github/workflows/"]).unwrap();
        assert!(avisos()[0].pending && avisos()[0].files.is_empty());
        assert!(sync.sync_all().unwrap()[0].ok);
        let a = avisos();
        assert_eq!(a.len(), 1);
        assert_eq!((a[0].issue, a[0].pr_number, a[0].open), (5, 40, true));
        assert_eq!(a[0].files, [".github/workflows/ci.yml"]);
        assert!(!a[0].pending && !a[0].truncated);

        // PR sem mudança: não relê. Mudou: relê com o ETag, e o 304 mantém.
        assert!(sync.sync_all().unwrap()[0].ok);
        assert_eq!(leituras(), [false]);
        let mut novo = pr(40, "feat/5-x");
        novo["updated_at"] = json!("2026-10-15T12:00:00Z");
        gh.set(&pulls_path(o, r, "feat/5-x"), json!([novo.clone()]));
        gh.set(&pull_path(o, r, 40), novo);
        assert!(sync.sync_all().unwrap()[0].ok);
        assert_eq!(leituras(), [false, true]);
        assert_eq!(avisos(), a);

        // A lista nova vale na hora; vazia desliga.
        configurar(&["docs/"]).unwrap();
        assert!(avisos().is_empty());
        configurar(&[]).unwrap();
        assert!(avisos().is_empty());
        assert_eq!(leituras().len(), 2);
    }

    /// #149: o login do token do hub vai ao `sync_state.me` do projeto, e
    /// os `login` dos responsáveis à issue do espelho.
    #[test]
    fn login_do_token_e_o_me_do_projeto() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("o", "r");
        gh.set("/user", json!({ "login": "fulano" }));
        gh.set(
            &issues_path(o, r, "open", None),
            json!([{ "number": 1, "title": "Issue 1", "state": "open", "labels": [],
                     "html_url": "https://github.com/o/r/issues/1",
                     "updated_at": "2026-10-14T10:00:00Z",
                     "assignees": [{ "login": "Fulano" }, { "login": "beltrano" }] }]),
        );
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        let hub = hub_com(o, r);
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        assert!(sync.sync_all().unwrap()[0].ok);
        let h = hub.lock();
        let pid = h.list_projects().unwrap()[0].id;
        assert_eq!(
            h.sync_state(pid).unwrap().unwrap().me.as_deref(),
            Some("fulano")
        );
        let i = h.get_issue(pid, 1).unwrap().unwrap();
        assert_eq!(i.assignees, ["Fulano", "beltrano"]);
        assert!(ct_core::is_assignee(&i.assignees, "fulano"));
    }

    /// #275: o token do sync do hub vem da conexão `github` padrão; trocar
    /// a credencial dela vale no próximo ciclo, sem reiniciar o hub. A
    /// fonte `secret` lê o store do hub no escopo do projeto.
    #[test]
    fn trocar_a_credencial_da_conexao_github_vale_no_sync_do_hub() {
        use ct_hub_store::{ConnectionPatch, NewConnection};
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("ghp_ficticio_novo");
        // O `gh` do hub dá outro token: sem a conexão, o sync falharia.
        let bin = fake_gh(tmp.path(), "ghp_ficticio_do_gh");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        let hub = hub_com(o, r);
        let velho = tmp.path().join("gh-velho.token");
        std::fs::write(&velho, "ghp_ficticio_velho\n").unwrap();
        let conn = hub
            .lock()
            .add_connection(&NewConnection {
                name: "github".into(),
                kind: ct_core::provider::ProviderKind::Github,
                endpoint: String::new(),
                credential: CredentialSource::File {
                    path: velho.display().to_string(),
                },
                options: json!({}),
            })
            .unwrap();
        let escopos = Arc::new(Mutex::new(Vec::new()));
        let vistos = Arc::clone(&escopos);
        let lookup: HubSecretLookup = Arc::new(move |scope: Option<&str>, name: &str| {
            vistos.lock().unwrap().push(scope.map(str::to_string));
            (name == "GH_TOKEN_ACME").then(|| "ghp_ficticio_novo".to_string())
        });
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events).with_secret_lookup(lookup);
        let r1 = sync.sync_all().unwrap();
        assert!(!r1[0].ok, "{r1:?}");
        assert!(r1[0].error.as_deref().unwrap().contains("401"), "{r1:?}");
        assert_eq!(ct_gh::fake::fake_gh_calls(tmp.path()), 0);

        hub.lock()
            .update_connection(
                conn.id,
                &ConnectionPatch {
                    credential: Some(CredentialSource::Secret {
                        name: "GH_TOKEN_ACME".into(),
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let r2 = sync.sync_all().unwrap();
        assert!(r2[0].ok, "{r2:?}");
        assert_eq!(
            escopos.lock().unwrap().as_slice(),
            [Some("acme/acme-web".to_string())]
        );
        assert_eq!(ct_gh::fake::fake_gh_calls(tmp.path()), 0);

        // Com a fonte `cli`, o `gh auth token` do `gh` do hub.
        hub.lock()
            .update_connection(
                conn.id,
                &ConnectionPatch {
                    credential: Some(CredentialSource::Cli),
                    ..Default::default()
                },
            )
            .unwrap();
        let r3 = sync.sync_all().unwrap();
        assert!(!r3[0].ok, "o gh dá um token que o GitHub recusa: {r3:?}");
        assert!(ct_gh::fake::fake_gh_calls(tmp.path()) >= 1);
    }

    /// O `gh` do hub sem login: o erro diz a conexão, que quem leu foi o hub
    /// e o que fazer, sem a dica do gpg-agent nem "terminal do ambiente".
    #[test]
    fn gh_sem_login_no_hub_cita_a_conexao_e_o_hub() {
        use ct_hub_store::NewConnection;
        let gh = FakeGitHub::start("ghp_ficticio");
        let client = GhClient::new(GhConfig::new(&gh.url(), "/bin/false"));
        let hub = hub_com("acme", "acme-web");
        hub.lock()
            .add_connection(&NewConnection {
                name: "github".into(),
                kind: ct_core::provider::ProviderKind::Github,
                endpoint: String::new(),
                credential: CredentialSource::Cli,
                options: json!({}),
            })
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub, client, "hub-id", events);
        let client = sync.client_for_new(None);
        let msg = sync.validate_repo(&client, "acme", "acme-web").unwrap_err();
        assert!(msg.contains("conexão github, lida pelo hub"), "{msg}");
        assert!(msg.contains("a CLI não tem login nesta máquina"), "{msg}");
        assert!(msg.contains("Hub › Conexões"), "{msg}");
        assert!(
            !msg.contains("gpg-agent") && !msg.contains("ambiente"),
            "{msg}"
        );
    }

    /// #275: o projeto que referencia uma conexão GitHub usa o token dela,
    /// não o da padrão.
    #[test]
    fn projeto_usa_a_conexao_github_que_referencia() {
        use ct_hub_store::{HubProjectPatch, NewConnection};
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("ghp_ficticio_acme");
        let bin = fake_gh(tmp.path(), "ghp_ficticio_do_gh");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("acme", "acme-web");
        gh.set(&issues_path(o, r, "open", None), json!([]));
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        let hub = hub_com(o, r);
        let conexao = |name: &str, token: &str| NewConnection {
            name: name.into(),
            kind: ct_core::provider::ProviderKind::Github,
            endpoint: String::new(),
            credential: CredentialSource::Command {
                cmd: format!("printf '{token}\\n'"),
            },
            options: json!({}),
        };
        hub.lock()
            .add_connection(&conexao("github", "ghp_ficticio_padrao"))
            .unwrap();
        let acme = hub
            .lock()
            .add_connection(&conexao("github-acme", "ghp_ficticio_acme"))
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        assert!(!sync.sync_all().unwrap()[0].ok, "a padrão dá outro token");

        let gh_cfg = ct_core::GithubConfig {
            connection: Some(acme.id),
        };
        hub.lock()
            .update_project(
                o,
                r,
                &HubProjectPatch {
                    tracker: Some(ct_core::TrackerConfig::Github(gh_cfg.clone())),
                    forge: Some(ct_core::ForgeConfig::Github(gh_cfg)),
                    ..Default::default()
                },
            )
            .unwrap();
        let res = sync.sync_all().unwrap();
        assert!(res[0].ok, "{res:?}");
        let p = hub.lock().find_project(o, r).unwrap().unwrap();
        assert!(sync
            .client_for_new(ct_core::github_connection(&p.tracker, &p.forge))
            .get_json("/repos/acme/acme-web/issues?x")
            .is_ok());
    }

    /// #89: o hub busca pelo mesmo `fetch`. O épico 1 do espelho do hub é
    /// apagado com a filha 2: a rodada não falha, os dois saem do espelho do
    /// hub e o work item da filha conclui com o motivo.
    #[test]
    fn epico_apagado_sai_do_espelho_do_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let (o, r) = ("o", "r");
        let issue = |n: i64, parent: Option<i64>, subs: i64| {
            json!({ "number": n, "title": format!("Issue {n}"), "state": "open",
                    "labels": [], "html_url": format!("https://github.com/o/r/issues/{n}"),
                    "updated_at": "2026-10-14T10:00:00Z",
                    "parent_issue_url": parent.map(|p| format!("https://api.github.com/repos/o/r/issues/{p}")),
                    "sub_issues_summary": { "total": subs } })
        };
        let open = issues_path(o, r, "open", None);
        let subs = sub_issues_path(o, r, 1);
        gh.set(
            &open,
            json!([issue(1, None, 1), issue(2, Some(1), 0), issue(3, None, 0)]),
        );
        gh.set(
            &issues_path(o, r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&subs, json!([issue(2, Some(1), 0)]));

        // Um ambiente tem o work item da filha 2 e envia ao hub.
        let outro = Ledger::open_in_memory().unwrap();
        let p = outro
            .add_project(&NewProject {
                name: "r".into(),
                gh_owner: o.into(),
                gh_repo: r.into(),
                repo_path: "/longe".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        outro
            .ensure_work_item(p.id, 2, WorkItemKind::Issue)
            .unwrap();
        let hub = hub_com(o, r);
        hub.lock()
            .ingest(outro.env_id(), "outro", &outro.outbox_pending(100).unwrap())
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        assert!(sync.sync_all().unwrap()[0].ok);
        let pid = hub.lock().list_projects().unwrap()[0].id;
        let nums = || -> Vec<i64> {
            let h = hub.lock();
            h.list_issues(pid)
                .unwrap()
                .iter()
                .map(|i| i.gh_number)
                .collect()
        };
        assert_eq!(nums(), vec![1, 2, 3]);

        gh.set(&open, json!([issue(3, None, 0)]));
        gh.fail_next(&subs, 410, &[]);
        let res = sync.sync_all().unwrap();
        assert!(res[0].ok && res[0].status_changes == 1, "{res:?}");
        assert_eq!(nums(), vec![3]);
        let h = hub.lock();
        assert_eq!(h.sync_states().unwrap()[0].last_error, None);
        let w = h.find_work_item(o, r, 2).unwrap().unwrap();
        assert_eq!(w.status, WorkItemStatus::Concluido);
        let ev = &h.list_events(w.id, 1).unwrap()[0];
        assert_eq!(ev.payload["cause"], "issue_gone");
        assert_eq!(
            ev.payload["reason"],
            "issue apagada ou transferida no GitHub"
        );
    }

    #[test]
    fn falha_fica_no_sync_state() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        // `gh` falso com outro token: a API recusa.
        let bin = fake_gh(tmp.path(), "errado");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        let outro = Ledger::open_in_memory().unwrap();
        let p = outro
            .add_project(&NewProject {
                name: "demo".into(),
                gh_owner: "o".into(),
                gh_repo: "r".into(),
                repo_path: "/x".into(),
                base_branch: "develop".into(),
                protected_branches: vec![],
            })
            .unwrap();
        outro
            .ensure_work_item(p.id, 1, WorkItemKind::Issue)
            .unwrap();
        let hub = hub_com("o", "r");
        hub.lock()
            .ingest(outro.env_id(), "a", &outro.outbox_pending(100).unwrap())
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let res = HubGithub::new(hub.clone(), client, "hub-id", events)
            .sync_all()
            .unwrap();
        assert!(!res[0].ok && res[0].error.is_some(), "{res:?}");
        let st = hub.lock().sync_states().unwrap();
        assert!(st[0].last_error.is_some());
    }

    /// Projeto Jira + GitLab: o hub não busca nada (o espelho vem do
    /// ambiente de sync) e não grava `sync_state` de erro.
    #[test]
    fn sync_do_hub_pula_projeto_jira() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        // Qualquer chamada falharia: o token do `gh` falso não confere.
        let bin = fake_gh(tmp.path(), "errado");
        let client = GhClient::new(GhConfig::new(&gh.url(), bin.to_str().unwrap()));
        let hub = SharedHub::new(Hub::open_in_memory().unwrap());
        let conexao = |kind: ct_core::provider::ProviderKind, endpoint: &str| {
            hub.lock()
                .add_connection(&ct_hub_store::NewConnection {
                    name: format!("{kind}-acme"),
                    kind,
                    endpoint: endpoint.into(),
                    credential: ct_core::provider::CredentialSource::Command {
                        cmd: format!("pass show {kind}"),
                    },
                    options: serde_json::json!({}),
                })
                .unwrap()
                .id
        };
        let jira = conexao(
            ct_core::provider::ProviderKind::Jira,
            "https://jira.example.com",
        );
        let gitlab = conexao(
            ct_core::provider::ProviderKind::Gitlab,
            "gitlab.example.com",
        );
        hub.lock()
            .add_project_with(
                &NewHubProject {
                    owner: "grupo/projeto".into(),
                    repo: "app".into(),
                    name: "app".into(),
                    base_branch: "develop".into(),
                    protected_branches: vec![],
                },
                &ct_hub_store::ProjectProvider {
                    tracker: ct_core::TrackerConfig::Jira(ct_core::JiraConfig {
                        project_key: "PROJ".into(),
                        active_sprint_only: true,
                        connection: Some(jira),
                        ..Default::default()
                    }),
                    forge: ct_core::ForgeConfig::Gitlab(ct_core::GitlabConfig {
                        connection: Some(gitlab),
                        path: "grupo/projeto/app".into(),
                        clone_url: "https://gitlab.example.com/grupo/projeto/app.git".into(),
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let (events, _) = broadcast::channel(16);
        let res = HubGithub::new(hub.clone(), client, "hub-id", events)
            .sync_all()
            .unwrap();
        assert!(res.is_empty(), "{res:?}");
        assert!(hub.lock().sync_states().unwrap().is_empty());
    }

    #[test]
    fn valida_repositorio_e_branch_com_o_token_do_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        gh.set(
            "/repos/deep-ion-ai/demo",
            json!({ "name": "Demo", "owner": { "login": "Deep-Ion-AI" } }),
        );
        gh.set("/repos/Deep-Ion-AI/Demo/branches/feat/a%20b", json!({}));
        let (events, _) = broadcast::channel(4);
        let g = HubGithub::new(
            SharedHub::new(Hub::open_in_memory().unwrap()),
            client,
            "hub-id",
            events,
        );
        // Sem conexão GitHub no hub: o `gh auth token` do `gh` configurado.
        let c = g.client_for_new(None);
        assert_eq!(
            g.validate_repo(&c, "deep-ion-ai", "demo").unwrap(),
            ("Deep-Ion-AI".to_string(), "Demo".to_string())
        );
        let e = g.validate_repo(&c, "x", "y").unwrap_err();
        assert!(e.contains("x/y") && e.contains("token"), "{e}");
        g.validate_branch(&c, "Deep-Ion-AI", "Demo", "feat/a b")
            .unwrap();
        let e = g
            .validate_branch(&c, "Deep-Ion-AI", "Demo", "develop")
            .unwrap_err();
        assert!(e.contains("develop"), "{e}");
        gh.fail_next("/repos/o/r", 500, &[]);
        let e = g.validate_repo(&c, "o", "r").unwrap_err();
        assert!(e.contains("não foi possível validar"), "{e}");
    }

    /// Hub com os projetos `o/a` e `o/b`, cada um com o work item #5 na
    /// branch `feat/5`, enviados por um ambiente.
    fn dois_projetos() -> SharedHub {
        let hub = hub_com("o", "a");
        hub.lock().add_project(&novo_hub("o", "b")).unwrap();
        let l = Ledger::open_in_memory().unwrap();
        for r in ["a", "b"] {
            let p = l
                .add_project(&NewProject {
                    name: r.into(),
                    gh_owner: "o".into(),
                    gh_repo: r.into(),
                    repo_path: format!("/x/{r}"),
                    base_branch: "develop".into(),
                    protected_branches: vec![],
                })
                .unwrap();
            let wi = l.ensure_work_item(p.id, 5, WorkItemKind::Issue).unwrap();
            l.set_work_item_branch(wi.id, "feat/5", "/x/wt").unwrap();
        }
        hub.lock()
            .ingest(l.env_id(), "env", &l.outbox_pending(1000).unwrap())
            .unwrap();
        hub
    }

    fn novo_hub(owner: &str, repo: &str) -> NewHubProject {
        NewHubProject {
            owner: owner.into(),
            repo: repo.into(),
            name: repo.into(),
            base_branch: "develop".into(),
            protected_branches: vec![],
        }
    }

    fn publica(gh: &FakeGitHub, r: &str) {
        gh.set(&issues_path("o", r, "open", None), json!([]));
        gh.set(
            &issues_path("o", r, "closed", Some(&closed_since(now_ms()))),
            json!([]),
        );
        gh.set(&pulls_path("o", r, "feat/5"), json!([pr(40, "feat/5")]));
    }

    /// Roda `sync_all` em outra thread e, assim que a busca de `o/a`
    /// começa, aplica `mexer` no hub.
    fn sync_com_mudanca_no_meio(
        hub: &SharedHub,
        gh: &FakeGitHub,
        client: GhClient,
        mexer: impl FnOnce(&Hub),
    ) -> Vec<ProjectSync> {
        gh.set_delay(Duration::from_millis(150));
        let (events, _) = broadcast::channel(16);
        let sync = Arc::new(HubGithub::new(hub.clone(), client, "hub-id", events));
        let s = Arc::clone(&sync);
        let t = std::thread::spawn(move || s.sync_all());
        let start = std::time::Instant::now();
        while gh.requests().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        mexer(&hub.lock());
        t.join().unwrap().expect("um projeto não aborta o ciclo")
    }

    /// Excluir e recadastrar durante a busca: o resultado antigo (com
    /// work item já purgado) é descartado e o outro projeto segue.
    #[test]
    fn projeto_recadastrado_durante_a_busca_e_descartado() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        publica(&gh, "a");
        publica(&gh, "b");
        let hub = dois_projetos();
        let a = hub.lock().find_project("o", "a").unwrap().unwrap().id;
        let res = sync_com_mudanca_no_meio(&hub, &gh, client, |h| {
            h.delete_project("o", "a").unwrap();
            h.add_project(&novo_hub("o", "a")).unwrap();
        });
        assert_eq!(res.len(), 1, "{res:?}");
        assert!(res[0].ok && res[0].project_id != a, "{res:?}");
        let h = hub.lock();
        assert!(h.sync_state(a).unwrap().is_none());
        let n: i64 = h
            .conn()
            .query_row(
                "SELECT count(*) FROM pr_cache WHERE project_id = ?1",
                [a],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
        let b = h.find_work_item("o", "b", 5).unwrap().unwrap();
        assert_eq!(b.status, WorkItemStatus::EmRevisao);
    }

    /// Falha na busca de um projeto excluído no meio: a lápide não ganha
    /// `sync_state` e o outro projeto segue.
    #[test]
    fn falha_de_projeto_excluido_durante_a_busca_nao_recria_sync_state() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        // `o/a` sem rotas: a busca falha com 404.
        publica(&gh, "b");
        let hub = dois_projetos();
        let a = hub.lock().find_project("o", "a").unwrap().unwrap().id;
        let res = sync_com_mudanca_no_meio(&hub, &gh, client, |h| {
            h.delete_project("o", "a").unwrap();
        });
        assert_eq!(res.len(), 1, "{res:?}");
        assert!(res[0].ok, "{res:?}");
        let h = hub.lock();
        assert!(h.sync_state(a).unwrap().is_none());
        // E a lápide segue sem sync_state mesmo chamando direto.
        h.record_sync_error(a, "x").unwrap();
        assert!(h.sync_state(a).unwrap().is_none());
        assert!(h.sync_states().unwrap().iter().all(|s| s.project_id != a));
    }

    /// #422: o projeto com erro espera o próprio backoff e os outros seguem
    /// em todo ciclo; o pedido sob demanda ignora o backoff e, com sucesso,
    /// devolve o projeto ao ciclo.
    #[test]
    fn falha_de_um_projeto_nao_atrasa_os_outros() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        // `o/a` sem rotas: a busca falha com 404.
        publica(&gh, "b");
        let hub = dois_projetos();
        let id = |r: &str| hub.lock().find_project("o", r).unwrap().unwrap().id;
        let (a, b) = (id("a"), id("b"));
        let (events, _rx) = broadcast::channel(64);
        let sync = HubGithub::new(hub.clone(), client, "hub-id", events);
        let ids = |r: &[ProjectSync]| r.iter().map(|p| (p.project_id, p.ok)).collect::<Vec<_>>();
        let hora = Duration::from_secs(3600);

        let mut r = ids(&sync.sync_due(hora).unwrap());
        r.sort();
        assert_eq!(r, vec![(a, false), (b, true)]);
        for _ in 0..2 {
            assert_eq!(ids(&sync.sync_due(hora).unwrap()), vec![(b, true)]);
        }
        // Sob demanda, ainda com erro: tenta já, e a espera continua.
        let r = sync.sync_now(a);
        assert!(!r.ok && r.error.is_some(), "{r:?}");
        assert_eq!(ids(&sync.sync_due(hora).unwrap()), vec![(b, true)]);
        // Consertado: o pedido funciona e o ciclo volta a incluir o projeto.
        publica(&gh, "a");
        assert!(sync.sync_now(a).ok);
        assert_eq!(sync.sync_due(hora).unwrap().len(), 2);
    }

    /// #422: o pedido de um projeto não espera o sync de outro em andamento.
    #[test]
    fn sync_de_um_projeto_nao_espera_o_de_outro() {
        let tmp = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(tmp.path(), "tok");
        let client = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(ct_gh::fake::FAKE_GH_TOKEN_TIMEOUT),
        );
        publica(&gh, "b");
        let hub = dois_projetos();
        let id = |r: &str| hub.lock().find_project("o", r).unwrap().unwrap().id;
        let (a, b) = (id("a"), id("b"));
        let (events, _rx) = broadcast::channel(64);
        let sync = Arc::new(HubGithub::new(hub.clone(), client, "hub-id", events));
        // `a` "em andamento": o lock dele preso aqui.
        let lock = Arc::clone(sync.running.lock().unwrap().entry(a).or_default());
        let _preso = lock.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let s = Arc::clone(&sync);
        std::thread::spawn(move || tx.send(s.sync_now(b)));
        let r = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("não espera o outro");
        assert!(r.ok, "{r:?}");
    }

    #[test]
    fn backoff_dobra_ate_o_teto() {
        let i = Duration::from_secs(180);
        assert_eq!(next_delay(i, 0), i);
        assert_eq!(next_delay(i, 1), i * 2);
        assert_eq!(next_delay(i, 20), MAX_BACKOFF);
        // Intervalo maior que o teto: nunca encurta.
        let longo = Duration::from_secs(3600);
        assert_eq!(next_delay(longo, 3), longo);
    }
}
