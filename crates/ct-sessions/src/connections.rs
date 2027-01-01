//! Credenciais das conexões do ambiente (#236, #274, #275, #277): as fontes
//! de token de cada projeto, o resolvedor com o cache e o cache de secrets.
//! Fica fora do [`crate::Sessions`] para o sync usar sem o ciclo de vida das
//! sessões (#242); as sessões usam o mesmo resolvedor, e por isso mascaram
//! o token que o sync resolveu.

use crate::paths::Dirs;
use crate::resolver::{self, CredentialResolver};
use crate::secrets::cached_secret;
use ct_core::provider::ProviderKind;
use ct_git::{GitError, RemoteAuth};
use ct_ledger::Project;
use ct_proc::Secret;
use ct_secrets::EnvCache;
use std::sync::Arc;

/// Fontes, resolvedor e cache de secrets das conexões. Clonar compartilha o
/// cache do resolvedor.
#[derive(Clone)]
pub struct Connections {
    shared: ct_core::SharedCredentials,
    dirs: Dirs,
    resolver: Arc<CredentialResolver>,
}

impl Connections {
    pub fn new(
        shared: ct_core::SharedCredentials,
        dirs: Dirs,
        resolver: Arc<CredentialResolver>,
    ) -> Self {
        Connections {
            shared,
            dirs,
            resolver,
        }
    }

    /// Conexões do hub do último pull e as sobrescritas deste ambiente
    /// ([`crate::SessionsConfig::credentials`]).
    pub fn shared(&self) -> &ct_core::SharedCredentials {
        &self.shared
    }

    /// Resolvedor de credencial do ambiente (#236).
    pub fn resolver(&self) -> &CredentialResolver {
        &self.resolver
    }

    /// Chave e cache de secrets deste ambiente.
    pub fn env_cache(&self) -> EnvCache {
        EnvCache::new(self.dirs.env_key_file(), self.dirs.secrets_cache_file())
    }

    /// Fonte do token do tipo `kind` do projeto neste ambiente (#274,
    /// #275): o comando de `[credentials]` que sobrou da conversão (#143),
    /// senão a da conexão do hub (a referenciada ou a padrão do tipo) com a
    /// sobrescrita `[connections]`, senão a de reserva do descritor
    /// ([`ct_core::SharedCredentials::source`]). `None` = nenhum lado do
    /// projeto é do tipo. Só para resolver aqui: o que vai ao hub sai do
    /// ledger, sem a sobrescrita.
    pub fn source(
        &self,
        project: &Project,
        kind: ct_core::provider::ProviderKind,
    ) -> Option<ct_core::EnvSource> {
        self.shared.source(
            &project.gh_owner,
            &project.gh_repo,
            &project.tracker,
            &project.forge,
            kind,
        )
    }

    /// As fontes de todos os tipos que o projeto usa, sem repetir o tipo
    /// (o GitHub nos dois lados conta uma vez).
    pub fn sources(
        &self,
        project: &Project,
    ) -> Vec<(ct_core::provider::ProviderKind, ct_core::EnvSource)> {
        let mut out: Vec<(ct_core::provider::ProviderKind, ct_core::EnvSource)> = Vec::new();
        for side in ct_core::provider::project_sides(&project.tracker, &project.forge) {
            if out.iter().any(|(k, _)| *k == side.kind) {
                continue;
            }
            out.extend(self.source(project, side.kind).map(|s| (side.kind, s)));
        }
        out
    }

    /// Fonte do token do Jira do projeto ([`Self::source`]). `None` = o
    /// rastreador não é Jira.
    pub fn jira_source(&self, project: &Project) -> Option<ct_core::EnvSource> {
        self.source(project, ct_core::provider::ProviderKind::Jira)
    }

    /// Fonte do token do GitLab do projeto ([`Self::source`]). `None` = a
    /// forja não é GitLab.
    pub fn gitlab_source(&self, project: &Project) -> Option<ct_core::EnvSource> {
        self.source(project, ct_core::provider::ProviderKind::Gitlab)
    }

    /// Fonte do token do GitHub do projeto ([`Self::source`]): sem a
    /// conexão no pull, o `gh auth token`. `None` = o projeto não usa o
    /// GitHub.
    pub fn github_source(&self, project: &Project) -> Option<ct_core::EnvSource> {
        self.source(project, ct_core::provider::ProviderKind::Github)
    }

    /// Token da conexão do tipo `kind` do projeto pelo resolvedor do
    /// ambiente (cache, sobrescrita `[connections]`, secret do cache): o
    /// mesmo do sync, e por isso no mascaramento das sessões. Usado no
    /// clone do GitLab por HTTPS (#281). Pode rodar o comando de credencial.
    pub fn connection_token(
        &self,
        project: &Project,
        kind: ct_core::provider::ProviderKind,
    ) -> std::result::Result<String, String> {
        self.resolve_token(project, kind)
            .map(|(t, _)| t.expose().to_string())
    }

    /// [`Self::connection_token`], dizendo se o token veio do cache.
    fn resolve_token(
        &self,
        project: &Project,
        kind: ProviderKind,
    ) -> std::result::Result<(Arc<Secret>, bool), String> {
        let source = self
            .source(project, kind)
            .map_or(ct_core::provider::CredentialSource::None, |s| s.source);
        let lookup = self.secret_lookup(project);
        self.resolver()
            .token_and_origin(resolver::Ask {
                key: &resolver::cache_key(kind, project.id),
                what: ct_core::provider::descriptor(kind).label(),
                source: &source,
                lookup: &lookup,
                deadline: ct_proc::CREDENTIAL_DEADLINE,
                cli: None,
            })
            .map_err(|e| e.to_string())
    }

    /// Roda `op`, uma operação do daemon com o remoto do projeto (#481).
    /// Primeiro só com a credencial do git do ambiente, como nas sessões
    /// (#334). Se o remoto a recusar (ou não houver nenhuma) e o projeto for
    /// do GitLab com clone por HTTPS, roda de novo com o token da conexão, só
    /// para o host do clone; um token do cache que for recusado é resolvido
    /// outra vez, como no sync. GitHub e SSH ficam na primeira tentativa.
    ///
    /// `op` pode rodar mais de uma vez: precisa poder recomeçar. O erro final
    /// de autenticação diz qual conexão conferir ([`GitError::Credential`]).
    pub fn with_remote_auth<T>(
        &self,
        project: &Project,
        op: impl Fn(&RemoteAuth) -> std::result::Result<T, GitError>,
    ) -> std::result::Result<T, GitError> {
        let mut last = match op(&RemoteAuth::default()) {
            Err(e) if e.is_auth() => e,
            other => return other,
        };
        let Some(url) = project
            .forge
            .gitlab()
            .map(|g| g.clone_url.trim())
            .filter(|u| ct_git::https_host(u).is_some())
        else {
            return Err(last);
        };
        let kind = ProviderKind::Gitlab;
        let mut refused: Option<Arc<Secret>> = None;
        let why = loop {
            let (token, cached) = match self.resolve_token(project, kind) {
                Ok(t) => t,
                Err(e) => break format!("não deu o token ({e})"),
            };
            // O mesmo token de novo: a fonte não tem outro.
            if refused.is_some_and(|r| r.expose() == token.expose()) {
                break "teve o token recusado".into();
            }
            let Some(auth) = RemoteAuth::token(url, token.expose()) else {
                break "deu um token vazio".into();
            };
            match op(&auth) {
                Err(e) if e.is_auth() => last = e,
                other => return other,
            }
            if !cached {
                break "teve o token recusado".into();
            }
            self.resolver()
                .invalidate(&resolver::cache_key(kind, project.id));
            refused = Some(token);
        };
        let hint = match self.project_connections(project).get(kind) {
            Some(c) => format!(
                "O git do ambiente não tem credencial aceita, e a conexão do GitLab \"{}\" {why}. \
                 Confira essa conexão em Hub › Conexões ou a sobrescrita dela neste ambiente",
                c.name
            ),
            None => "O git do ambiente não tem credencial aceita, e o projeto não tem conexão \
                     do GitLab neste ambiente. Configure-a em Hub › Conexões"
                .into(),
        };
        Err(GitError::Credential {
            cause: Box::new(last),
            hint,
        })
    }

    /// As conexões do projeto neste ambiente (#277): as do último pull, com
    /// a fonte efetiva daqui ([`ct_core::SharedCredentials::resolve`]). É
    /// daqui que o sync, as sessões, os templates e os links leem a URL do
    /// Jira, o host do GitLab, o `config_file` do jira-cli e os prefixos.
    pub fn project_connections(&self, project: &Project) -> ct_core::ResolvedConnections {
        self.shared
            .resolve(
                &project.gh_owner,
                &project.gh_repo,
                &project.tracker,
                &project.forge,
            )
            .0
    }

    /// Busca de secret do resolvedor para as conexões do projeto (fonte
    /// `Secret`, #274): o valor atual no cache de secrets do ambiente, pelas
    /// regras do spawn e do `ctower secret get` ([`cached_secret`]).
    pub fn secret_lookup<'a>(
        &'a self,
        project: &'a Project,
    ) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| cached_secret(&self.env_cache(), project, name)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::{connection, git_in, FakeClaude, GitlabOrigin, TestEnv};
    use ct_core::provider::{CredentialSource, ProviderKind};
    use std::path::Path;

    struct Gl {
        env: TestEnv,
        origin: GitlabOrigin,
    }

    /// Projeto Jira + GitLab com clone por `clone_url`, modo autônomo ligado
    /// e a conexão `gitlab-acme` com o comando `cmd`. O git do ambiente não
    /// tem credencial.
    fn setup_url(cmd: &str, clone_url: &str) -> Gl {
        let env = TestEnv::new(FakeClaude::sleep(30));
        let bare = env.tmp.path().join("origin.git");
        let o = bare.to_string_lossy().to_string();
        git_in(env.tmp.path(), &["init", "-q", "--bare", &o]);
        git_in(&env.repo, &["remote", "add", "origin", &o]);
        git_in(&env.repo, &["push", "-q", "-u", "origin", "develop"]);
        let origin = GitlabOrigin::new(&env.repo, &bare);
        env.assign_config(1, |p| {
            p.tracker = ct_core::TrackerConfig::Jira(ct_core::JiraConfig {
                project_key: "ACME".into(),
                connection: Some(7),
                ..Default::default()
            });
            p.forge = ct_core::ForgeConfig::Gitlab(ct_core::GitlabConfig {
                connection: Some(8),
                path: "acme/acme-web".into(),
                clone_url: clone_url.into(),
            });
            p.autonomy = ct_core::AutonomyConfig {
                enabled: true,
                env_id: Some("env-auto".into()),
                ..Default::default()
            };
            p.autonomy_runner = true;
        });
        env.connect(vec![connection(
            8,
            ProviderKind::Gitlab,
            GitlabOrigin::HOST,
            CredentialSource::Command { cmd: cmd.into() },
        )]);
        Gl { env, origin }
    }

    fn setup(cmd: &str) -> Gl {
        setup_url(cmd, GitlabOrigin::URL)
    }

    /// Comando de credencial que registra cada execução em `marca`.
    fn counted(marca: &Path, token: &str) -> String {
        format!("echo x >> '{}'; printf '{token}\\n'", marca.display())
    }

    fn runs(marca: &Path) -> usize {
        std::fs::read_to_string(marca)
            .unwrap_or_default()
            .lines()
            .count()
    }

    impl Gl {
        fn prepare(&self, n: i64) -> crate::Result<crate::epic_run::EpicBranch> {
            self.env
                .sessions
                .prepare_epic_branch(self.env.project_id, n, "Login novo", false)
        }

        fn has(&self, branch: &str) -> bool {
            ct_git::branch_sha(&self.origin.bare, branch)
                .unwrap()
                .is_some()
        }

        /// Commit em `branch` direto no servidor.
        fn commit_on_server(&self, branch: &str, file: &str) {
            let dir = self.env.tmp.path().join(format!("outro-{file}"));
            let (from, to) = (self.origin.bare.to_str().unwrap(), dir.to_str().unwrap());
            git_in(
                self.env.tmp.path(),
                &["clone", "-q", "-b", branch, from, to],
            );
            std::fs::write(dir.join(file), "x\n").unwrap();
            git_in(&dir, &["add", "."]);
            git_in(&dir, &["commit", "-q", "-m", file]);
            git_in(&dir, &["push", "-q", "origin", branch]);
        }

        fn assert_no_token(&self, text: &str) {
            for t in [GitlabOrigin::TOKEN, GitlabOrigin::BASIC] {
                assert!(!text.contains(t), "{text}");
            }
        }
    }

    /// #481: sem credencial do git no ambiente, a execução de épico publica a
    /// `wip` com o token da conexão, que não fica no clone.
    #[test]
    fn execucao_de_epico_usa_o_token_da_conexao() {
        let g = setup("printf 'tok-ficticio\\n'");
        let b = g.prepare(20).unwrap();
        assert_eq!(b.published, "base");
        assert!(g.has(&b.branch));
        let acessos = g.origin.accesses();
        assert_eq!(acessos[0], "recusado", "a do ambiente vem primeiro");
        assert!(acessos[1..].iter().all(|a| a == "token"), "{acessos:?}");
        let config = std::fs::read_to_string(g.env.repo.join(".git/config")).unwrap();
        g.assert_no_token(&config);
        assert!(config.contains(GitlabOrigin::URL) && !config.contains("extraHeader"));
    }

    /// #481: o modo autônomo cria, alinha e envia a branch de integração, e a
    /// sub-issue sai da `wip` do servidor, também só com o token da conexão.
    #[test]
    fn modo_autonomo_e_sub_issue_usam_o_token_da_conexao() {
        let g = setup("printf 'tok-ficticio\\n'");
        let (s, id) = (&g.env.sessions, g.env.project_id);
        let r = s.autonomy_setup(id, None).unwrap();
        assert_eq!(r.state, ct_core::AutonomyState::Ok, "{r:?}");
        g.commit_on_server(&r.branch, "da-wip.txt");
        g.commit_on_server("develop", "da-base.txt");
        let r = s.autonomy_align(id, None).unwrap();
        assert_eq!(r.state, ct_core::AutonomyState::Ok, "{r:?}");
        assert!(ct_git::is_ancestor(&g.origin.bare, "develop", &r.branch).unwrap());

        g.commit_on_server(&r.branch, "bloqueante.txt");
        let sess = s
            .start_epic_run(g.env.request(12, "Depende"), &r.branch)
            .unwrap();
        assert!(Path::new(&sess.cwd).join("bloqueante.txt").is_file());
        s.kill(&sess.id).unwrap();
        assert!(g.origin.accesses().iter().any(|a| a == "token"));
    }

    /// #481: com credencial do git no ambiente, vale ela, e o comando da
    /// conexão nem roda.
    #[test]
    fn credencial_do_ambiente_vale_primeiro() {
        let tmp = tempfile::tempdir().unwrap();
        let marca = tmp.path().join("marca");
        let g = setup(&counted(&marca, GitlabOrigin::TOKEN));
        g.origin.env_credential();
        g.prepare(20).unwrap();
        let acessos = g.origin.accesses();
        assert!(acessos.iter().all(|a| a == "ambiente"), "{acessos:?}");
        assert_eq!(runs(&marca), 0);
    }

    /// #481: token do cache recusado é resolvido de novo uma vez, como no
    /// sync.
    #[test]
    fn token_vencido_no_cache_e_renovado() {
        let tmp = tempfile::tempdir().unwrap();
        let valor = tmp.path().join("valor");
        std::fs::write(&valor, "tok-vencido\n").unwrap();
        let g = setup(&format!("cat '{}'", valor.display()));
        let p = g.env.sessions.ledger().get_project(g.env.project_id);
        let p = p.unwrap();
        let sessions = &g.env.sessions;
        sessions.connection_token(&p, ProviderKind::Gitlab).unwrap();
        std::fs::write(&valor, GitlabOrigin::TOKEN).unwrap();
        g.prepare(20).unwrap();
        let acessos = g.origin.accesses();
        assert_eq!(acessos[..3], ["recusado", "recusado", "token"]);
    }

    /// #481: recusado o token também, o erro diz a conexão, sem o valor, e o
    /// comando de credencial não roda em laço.
    #[test]
    fn erro_diz_a_conexao_sem_o_token() {
        let tmp = tempfile::tempdir().unwrap();
        let marca = tmp.path().join("marca");
        let g = setup(&counted(&marca, "tok-errado"));
        for vezes in [1, 2] {
            let e = g.prepare(20).unwrap_err().to_string();
            assert!(e.contains("Authentication failed"), "{e}");
            assert!(e.contains("\"gitlab-acme\" teve o token recusado"), "{e}");
            assert!(e.contains("Hub › Conexões"), "{e}");
            // base64 de `oauth2:tok-errado`, que o servidor falso ecoa.
            assert!(e.contains("(Authorization: Basic ***)"), "{e}");
            assert!(!e.contains("tok-errado"), "{e}");
            assert_eq!(runs(&marca), vezes);
        }
        let r = g.env.sessions.autonomy_setup(g.env.project_id, None);
        let r = r.unwrap();
        assert_eq!(r.state, ct_core::AutonomyState::Error);
        assert!(r.message.unwrap().contains("\"gitlab-acme\""));

        // A fonte que falha também aponta a conexão.
        let g = setup("exit 3");
        let e = g.prepare(20).unwrap_err().to_string();
        assert!(e.contains("could not read Username"), "{e}");
        assert!(e.contains("\"gitlab-acme\" não deu o token"), "{e}");
    }

    /// #481: com o clone por SSH no cadastro, ou no GitHub, nada muda: uma
    /// tentativa, o erro do git e nenhum comando de credencial.
    #[test]
    fn ssh_e_github_ficam_como_antes() {
        let tmp = tempfile::tempdir().unwrap();
        let marca = tmp.path().join("marca");
        let cmd = counted(&marca, GitlabOrigin::TOKEN);
        let ssh = setup_url(&cmd, "git@gitlab.example.com:acme/acme-web.git");
        let github = setup(&cmd);
        github.env.assign_config(2, |p| {
            p.tracker = ct_core::TrackerConfig::default();
            p.forge = ct_core::ForgeConfig::default();
        });
        for g in [ssh, github] {
            let e = g.prepare(20).unwrap_err().to_string();
            assert!(e.contains("could not read Username"), "{e}");
            assert!(!e.contains("Conexões"), "{e}");
            assert_eq!(g.origin.accesses(), ["recusado"]);
        }
        assert_eq!(runs(&marca), 0);
    }
}
