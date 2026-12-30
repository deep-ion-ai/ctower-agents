//! Branch de integração do modo autônomo (issue #181): criar no remoto a
//! partir da base e trazer a base para ela (merge ou rebase) antes de cada
//! issue autônoma.
//!
//! Nada aqui mexe na árvore de trabalho do clone principal (onde pode haver
//! uma sessão do projeto): o alinhamento roda num worktree temporário,
//! destacado, removido no fim mesmo em caso de erro.
//!
//! Cada função recebe a credencial do remoto (`auth`, #481) e pode ser
//! chamada de novo do começo depois de uma recusa de autenticação.

use crate::{ref_exists, run, run_env, run_net, valid_branch, GitError, RemoteAuth};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Como trazer a base para a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Merge,
    Rebase,
}

/// Resultado do alinhamento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignOutcome {
    /// A base já estava contida na branch.
    UpToDate,
    /// A base entrou e a branch foi enviada ao remoto.
    Updated,
    /// Conflito: nada foi enviado; os arquivos em conflito.
    Conflict { files: Vec<String> },
}

const REMOTE: &str = "origin";

/// Busca `base` e `branch` do `origin` para `refs/remotes/origin/*`. A
/// branch pode não existir no remoto (não é erro).
fn fetch(repo: &Path, branch: &str, base: &str, auth: &RemoteAuth) -> Result<(), GitError> {
    run_net(
        repo,
        [
            "fetch",
            "--quiet",
            REMOTE,
            &format!("+refs/heads/{base}:refs/remotes/{REMOTE}/{base}"),
        ],
        auth,
    )?;
    let Err(e) = fetch_branch(repo, branch, auth) else {
        return Ok(());
    };
    // Sem a branch no remoto o fetch falha: só some a referência local. Prazo,
    // rede e autenticação não querem dizer isso (#481): quem diz é o remoto,
    // que responde ao `ls-remote` sem a branch.
    if matches!(e, GitError::Timeout { .. }) || remote_has(repo, branch, auth)? {
        return Err(e);
    }
    let _ = run(
        repo,
        [
            "update-ref",
            "-d",
            &format!("refs/remotes/{REMOTE}/{branch}"),
        ],
    );
    Ok(())
}

/// A branch existe no `origin` agora. Erro se o remoto não respondeu.
fn remote_has(repo: &Path, branch: &str, auth: &RemoteAuth) -> Result<bool, GitError> {
    let reference = format!("refs/heads/{branch}");
    run_net(repo, ["ls-remote", "--quiet", REMOTE, &reference], auth).map(|o| !o.is_empty())
}

/// Cria `branch` no `origin` a partir de `origin/<base>`, se ela ainda não
/// existe lá. `true` = criou. A base precisa existir no remoto.
pub fn ensure_remote_branch(
    repo: &Path,
    branch: &str,
    base: &str,
    auth: &RemoteAuth,
) -> Result<bool, GitError> {
    valid_branch(branch)?;
    valid_branch(base)?;
    fetch(repo, branch, base, auth)?;
    if ref_exists(repo, &format!("refs/remotes/{REMOTE}/{branch}"))? {
        return Ok(false);
    }
    run_net(
        repo,
        [
            "push",
            "--quiet",
            REMOTE,
            &format!("refs/remotes/{REMOTE}/{base}:refs/heads/{branch}"),
        ],
        auth,
    )?;
    fetch(repo, branch, base, auth)?;
    Ok(true)
}

/// Atualiza `refs/remotes/origin/<branch>` com a branch do `origin` (a
/// `wip` do épico antes do worktree de uma sub-issue, #341). Branch que não
/// existe no remoto é erro.
pub fn fetch_branch(repo: &Path, branch: &str, auth: &RemoteAuth) -> Result<(), GitError> {
    valid_branch(branch)?;
    run_net(
        repo,
        [
            "fetch",
            "--quiet",
            REMOTE,
            &format!("+refs/heads/{branch}:refs/remotes/{REMOTE}/{branch}"),
        ],
        auth,
    )?;
    Ok(())
}

/// Como [`publish_branch`] deixou a branch no remoto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Published {
    /// Já existia no `origin`; nada mudou.
    Existing,
    /// Só existia no clone: a branch local subiu como está.
    FromLocal,
    /// Não existia: criada no `origin` a partir de `origin/<base>`.
    FromBase,
}

/// Garante `branch` no `origin` (branch de integração do épico, #341): se
/// ela já está lá, nada muda; se existe só no clone (uma sessão antiga do
/// épico a criou sem push), sobe a local; senão, cria a partir de
/// `origin/<base>`. Não mexe em árvore de trabalho nenhuma.
pub fn publish_branch(
    repo: &Path,
    branch: &str,
    base: &str,
    auth: &RemoteAuth,
) -> Result<Published, GitError> {
    valid_branch(branch)?;
    valid_branch(base)?;
    fetch(repo, branch, base, auth)?;
    if ref_exists(repo, &format!("refs/remotes/{REMOTE}/{branch}"))? {
        return Ok(Published::Existing);
    }
    if ref_exists(repo, &format!("refs/heads/{branch}"))? {
        run_net(
            repo,
            [
                "push",
                "--quiet",
                REMOTE,
                &format!("refs/heads/{branch}:refs/heads/{branch}"),
            ],
            auth,
        )?;
        fetch(repo, branch, base, auth)?;
        return Ok(Published::FromLocal);
    }
    ensure_remote_branch(repo, branch, base, auth)?;
    Ok(Published::FromBase)
}

/// Resultado de [`refresh_branch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refreshed {
    /// Como a branch ficou no `origin`.
    pub published: Published,
    /// A base em relação à branch, depois do envio: já contida, trazida
    /// (fast-forward ou merge) ou em conflito (nada enviado).
    pub aligned: AlignOutcome,
}

/// Garante a branch de integração do épico no `origin` em dia com a base,
/// para uma execução nova (#396):
///
/// - no `origin`: fica, e a base entra nela (fast-forward quando a branch
///   está toda na base, senão merge, sem force); conflito não envia nada;
/// - só no clone, com trabalho fora da base e `integrated` falso: sobe a
///   local (como [`publish_branch`]) e a base entra nela;
/// - senão (apagada depois do merge do épico, ou nunca criada): nasce de
///   `origin/<base>`. A cópia local velha, se não estiver em uso em
///   nenhum worktree, passa a apontar para a nova.
///
/// `integrated` = o PR `branch → base` já foi mesclado: a cópia local é da
/// execução anterior e não sobe. Não mexe em árvore de trabalho nenhuma.
pub fn refresh_branch(
    repo: &Path,
    branch: &str,
    base: &str,
    integrated: bool,
    auth: &RemoteAuth,
) -> Result<Refreshed, GitError> {
    valid_branch(branch)?;
    valid_branch(base)?;
    fetch(repo, branch, base, auth)?;
    let remote_branch = format!("{REMOTE}/{branch}");
    let remote_base = format!("{REMOTE}/{base}");
    let local = format!("refs/heads/{branch}");
    let published = if ref_exists(repo, &format!("refs/remotes/{remote_branch}"))? {
        Published::Existing
    } else if ref_exists(repo, &local)?
        && !integrated
        && !crate::is_ancestor(repo, &local, &remote_base)?
    {
        run_net(
            repo,
            ["push", "--quiet", REMOTE, &format!("{local}:{local}")],
            auth,
        )?;
        fetch(repo, branch, base, auth)?;
        Published::FromLocal
    } else {
        ensure_remote_branch(repo, branch, base, auth)?;
        if ref_exists(repo, &local)? && crate::worktree_with_branch(repo, branch)?.is_none() {
            run(
                repo,
                ["branch", "--force", "--no-track", branch, &remote_branch],
            )?;
        }
        return Ok(Refreshed {
            published: Published::FromBase,
            aligned: AlignOutcome::UpToDate,
        });
    };
    // Toda na base (o merge do épico anterior, por exemplo): avança sem
    // commit de merge.
    if !crate::is_ancestor(repo, &remote_base, &remote_branch)?
        && crate::is_ancestor(repo, &remote_branch, &remote_base)?
    {
        run_net(
            repo,
            [
                "push",
                "--quiet",
                REMOTE,
                &format!("refs/remotes/{remote_base}:refs/heads/{branch}"),
            ],
            auth,
        )?;
        fetch(repo, branch, base, auth)?;
        return Ok(Refreshed {
            published,
            aligned: AlignOutcome::Updated,
        });
    }
    let aligned = align_branch(repo, branch, base, Strategy::Merge, auth)?;
    Ok(Refreshed { published, aligned })
}

/// Worktree temporário destacado, removido no `drop`.
struct TempWorktree {
    repo: PathBuf,
    path: PathBuf,
}

impl TempWorktree {
    fn add(repo: &Path, start: &str) -> Result<Self, GitError> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ct-align-{}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let p: OsString = path.clone().into_os_string();
        run(
            repo,
            [
                OsString::from("worktree"),
                "add".into(),
                "--detach".into(),
                "--quiet".into(),
                p,
                start.into(),
            ],
        )?;
        Ok(TempWorktree {
            repo: repo.to_path_buf(),
            path,
        })
    }
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        let _ = run(
            &self.repo,
            [
                OsString::from("worktree"),
                "remove".into(),
                "--force".into(),
                self.path.clone().into_os_string(),
            ],
        );
        let _ = std::fs::remove_dir_all(&self.path);
        let _ = run(&self.repo, ["worktree", "prune"]);
    }
}

/// Identidade do commit de merge: a do git do ambiente; sem ela, a do
/// Control Tower (para o merge não falhar por falta de `user.email`).
fn identity(repo: &Path) -> Vec<(&'static str, OsString)> {
    let has = |k: &str| {
        run(repo, ["config", "--get", k])
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    };
    let mut env = Vec::new();
    if !has("user.name") {
        env.push(("GIT_AUTHOR_NAME", OsString::from("Control Tower")));
        env.push(("GIT_COMMITTER_NAME", OsString::from("Control Tower")));
    }
    if !has("user.email") {
        env.push(("GIT_AUTHOR_EMAIL", OsString::from("ctower@localhost")));
        env.push(("GIT_COMMITTER_EMAIL", OsString::from("ctower@localhost")));
    }
    env
}

/// Arquivos em conflito no worktree.
fn conflicted(dir: &Path) -> Vec<String> {
    run(dir, ["diff", "--name-only", "--diff-filter=U"])
        .map(|o| o.lines().map(String::from).collect())
        .unwrap_or_default()
}

/// Traz `origin/<base>` para `branch` no remoto. A branch precisa existir
/// no remoto ([`ensure_remote_branch`]). No conflito, desfaz tudo e não
/// envia nada.
pub fn align_branch(
    repo: &Path,
    branch: &str,
    base: &str,
    strategy: Strategy,
    auth: &RemoteAuth,
) -> Result<AlignOutcome, GitError> {
    valid_branch(branch)?;
    valid_branch(base)?;
    fetch(repo, branch, base, auth)?;
    let remote_branch = format!("{REMOTE}/{branch}");
    let remote_base = format!("{REMOTE}/{base}");
    if !ref_exists(repo, &format!("refs/remotes/{remote_branch}"))? {
        return Err(GitError::Failed {
            args: format!("align {branch}"),
            stderr: format!("a branch {branch} não existe no remoto"),
        });
    }
    if crate::is_ancestor(repo, &remote_base, &remote_branch)? {
        return Ok(AlignOutcome::UpToDate);
    }
    let old = run(repo, ["rev-parse", "--verify", &remote_branch])?;
    let wt = TempWorktree::add(repo, &remote_branch)?;
    let env = identity(repo);
    let applied = match strategy {
        Strategy::Merge => run_env(
            &wt.path,
            [
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                &format!("chore: alinha {branch} com {base}"),
                &remote_base,
            ],
            &env,
        ),
        Strategy::Rebase => run_env(&wt.path, ["rebase", &remote_base], &env),
    };
    if applied.is_err() {
        let files = conflicted(&wt.path);
        let abort = match strategy {
            Strategy::Merge => "merge",
            Strategy::Rebase => "rebase",
        };
        let _ = run(&wt.path, [abort, "--abort"]);
        return match (files.is_empty(), applied) {
            // Falhou sem conflito (identidade, hook...): é erro, não conflito.
            (true, Err(e)) => Err(e),
            _ => Ok(AlignOutcome::Conflict { files }),
        };
    }
    let target = format!("HEAD:refs/heads/{branch}");
    match strategy {
        Strategy::Merge => run_net(&wt.path, ["push", "--quiet", REMOTE, &target], auth)?,
        Strategy::Rebase => run_net(
            &wt.path,
            [
                "push",
                "--quiet",
                &format!("--force-with-lease=refs/heads/{branch}:{old}"),
                REMOTE,
                &target,
            ],
            auth,
        )?,
    };
    drop(wt);
    fetch(repo, branch, base, auth)?;
    Ok(AlignOutcome::Updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Só a credencial do ambiente.
    fn env_auth() -> RemoteAuth {
        RemoteAuth::default()
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Teste")
            .env("GIT_AUTHOR_EMAIL", "teste@example.com")
            .env("GIT_COMMITTER_NAME", "Teste")
            .env("GIT_COMMITTER_EMAIL", "teste@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Remoto `acme-web.git` (bare) com `develop`, e um clone dele.
    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let remote = t.path().join("acme-web.git");
        let seed = t.path().join("seed");
        let clone = t.path().join("acme-web");
        std::fs::create_dir_all(&seed).unwrap();
        git(
            t.path(),
            &["init", "--quiet", "--bare", remote.to_str().unwrap()],
        );
        git(&seed, &["init", "--quiet", "-b", "develop"]);
        std::fs::write(seed.join("app.txt"), "linha 1\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "--quiet", "-m", "inicial"]);
        git(
            &seed,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&seed, &["push", "--quiet", "origin", "develop"]);
        git(
            t.path(),
            &[
                "clone",
                "--quiet",
                "-b",
                "develop",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        (t, seed, clone)
    }

    fn commit(dir: &Path, branch: &str, file: &str, text: &str) {
        git(dir, &["fetch", "--quiet", "origin"]);
        git(
            dir,
            &[
                "checkout",
                "--quiet",
                "-B",
                branch,
                &format!("origin/{branch}"),
            ],
        );
        std::fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "--quiet", "-m", &format!("muda {file}")]);
        git(dir, &["push", "--quiet", "origin", branch]);
    }

    fn remote_sha(dir: &Path, branch: &str) -> String {
        git(
            dir,
            &["ls-remote", "origin", &format!("refs/heads/{branch}")],
        )
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
    }

    #[test]
    fn cria_a_branch_no_remoto_a_partir_da_base_uma_vez() {
        let (_t, seed, clone) = setup();
        assert!(ensure_remote_branch(&clone, "wip/autonoma", "develop", &env_auth()).unwrap());
        assert_eq!(
            remote_sha(&seed, "wip/autonoma"),
            remote_sha(&seed, "develop")
        );
        assert!(!ensure_remote_branch(&clone, "wip/autonoma", "develop", &env_auth()).unwrap());
        // A base precisa existir.
        assert!(ensure_remote_branch(&clone, "wip/outra", "inexistente", &env_auth()).is_err());
        assert!(ensure_remote_branch(&clone, "-x", "develop", &env_auth()).is_err());
    }

    #[test]
    fn publica_a_branch_do_epico_sem_trocar_a_que_existe() {
        let (_t, seed, clone) = setup();
        // Nem no remoto nem no clone: nasce da base.
        assert_eq!(
            publish_branch(&clone, "wip/10-x", "develop", &env_auth()).unwrap(),
            Published::FromBase
        );
        assert_eq!(remote_sha(&seed, "wip/10-x"), remote_sha(&seed, "develop"));
        assert_eq!(
            publish_branch(&clone, "wip/10-x", "develop", &env_auth()).unwrap(),
            Published::Existing
        );
        // Só no clone, com um commit: sobe a local, não a base.
        git(&clone, &["branch", "wip/20-y", "origin/develop"]);
        git(&clone, &["checkout", "--quiet", "wip/20-y"]);
        std::fs::write(clone.join("acme-20.txt"), "local\n").unwrap();
        git(&clone, &["add", "acme-20.txt"]);
        git(&clone, &["commit", "--quiet", "-m", "trabalho local"]);
        let local = git(&clone, &["rev-parse", "wip/20-y"]).trim().to_string();
        git(&clone, &["checkout", "--quiet", "--detach"]);
        assert_eq!(
            publish_branch(&clone, "wip/20-y", "develop", &env_auth()).unwrap(),
            Published::FromLocal
        );
        assert_eq!(remote_sha(&seed, "wip/20-y"), local);
        assert!(publish_branch(&clone, "wip/30-z", "inexistente", &env_auth()).is_err());
        assert!(publish_branch(&clone, "-x", "develop", &env_auth()).is_err());
    }

    /// #396: a `wip` apagada depois do merge do épico nasce de novo da base,
    /// sem subir a cópia velha do clone; a `wip` que ficou no `origin` e está
    /// atrás da base recebe a base.
    #[test]
    fn refresh_recria_a_wip_integrada_e_traz_a_base() {
        let (_t, seed, clone) = setup();
        // Execução 1: a wip/10-x no clone e no origin, mesclada na develop
        // (merge commit) e apagada no origin.
        commit(&seed, "develop", "base.txt", "base\n");
        ensure_remote_branch(&clone, "wip/10-x", "develop", &env_auth()).unwrap();
        commit(&seed, "wip/10-x", "acme-10.txt", "execução 1\n");
        git(&clone, &["fetch", "--quiet", "origin"]);
        git(&clone, &["branch", "wip/10-x", "origin/wip/10-x"]);
        git(&seed, &["checkout", "--quiet", "develop"]);
        git(&seed, &["pull", "--quiet", "origin", "develop"]);
        git(
            &seed,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge",
                "origin/wip/10-x",
            ],
        );
        git(&seed, &["push", "--quiet", "origin", "develop"]);
        // A develop anda depois do merge, e o squash deixa a cópia local
        // fora da base: só `integrated` impede que ela suba.
        commit(&seed, "develop", "depois.txt", "depois\n");
        git(
            &seed,
            &["push", "--quiet", "origin", "--delete", "wip/10-x"],
        );
        git(&clone, &["checkout", "--quiet", "wip/10-x"]);
        std::fs::write(clone.join("squash.txt"), "só no clone\n").unwrap();
        git(&clone, &["add", "squash.txt"]);
        git(&clone, &["commit", "--quiet", "-m", "fora da base"]);
        git(&clone, &["checkout", "--quiet", "--detach"]);
        let r = refresh_branch(&clone, "wip/10-x", "develop", true, &env_auth()).unwrap();
        assert_eq!(
            r,
            Refreshed {
                published: Published::FromBase,
                aligned: AlignOutcome::UpToDate
            }
        );
        assert_eq!(remote_sha(&seed, "wip/10-x"), remote_sha(&seed, "develop"));
        // A cópia local (fora de uso) acompanha a nova.
        assert_eq!(
            git(&clone, &["rev-parse", "wip/10-x"]),
            remote_sha(&seed, "develop")
        );

        // Já no origin e em dia: nada muda.
        let r = refresh_branch(&clone, "wip/10-x", "develop", true, &env_auth()).unwrap();
        assert_eq!(
            (r.published, r.aligned),
            (Published::Existing, AlignOutcome::UpToDate)
        );

        // A base anda: a wip, toda contida nela, avança sem merge.
        commit(&seed, "develop", "outra.txt", "outra\n");
        let r = refresh_branch(&clone, "wip/10-x", "develop", false, &env_auth()).unwrap();
        assert_eq!(
            (r.published, r.aligned),
            (Published::Existing, AlignOutcome::Updated)
        );
        assert_eq!(remote_sha(&seed, "wip/10-x"), remote_sha(&seed, "develop"));

        // Trabalho na wip e na base: a base entra por merge.
        commit(&seed, "wip/10-x", "acme-11.txt", "execução 2\n");
        let work = remote_sha(&seed, "wip/10-x");
        commit(&seed, "develop", "mais.txt", "mais\n");
        let r = refresh_branch(&clone, "wip/10-x", "develop", false, &env_auth()).unwrap();
        assert_eq!(r.aligned, AlignOutcome::Updated);
        git(&seed, &["fetch", "--quiet", "origin"]);
        git(
            &seed,
            &[
                "merge-base",
                "--is-ancestor",
                "origin/develop",
                "origin/wip/10-x",
            ],
        );
        git(
            &seed,
            &["merge-base", "--is-ancestor", &work, "origin/wip/10-x"],
        );

        // Conflito: nada é enviado.
        commit(&seed, "wip/10-x", "app.txt", "da wip\n");
        commit(&seed, "develop", "app.txt", "da base\n");
        let before = remote_sha(&seed, "wip/10-x");
        let r = refresh_branch(&clone, "wip/10-x", "develop", false, &env_auth()).unwrap();
        assert_eq!(
            r.aligned,
            AlignOutcome::Conflict {
                files: vec!["app.txt".into()]
            }
        );
        assert_eq!(remote_sha(&seed, "wip/10-x"), before);
        assert_eq!(crate::list_worktrees(&clone).unwrap().len(), 1);
    }

    /// #396: a branch só no clone sobe quando tem trabalho fora da base e o
    /// épico não foi integrado; contida na base, nasce da base.
    #[test]
    fn refresh_sobe_a_local_so_com_trabalho_novo() {
        let (_t, seed, clone) = setup();
        git(&clone, &["branch", "wip/20-y", "origin/develop"]);
        git(&clone, &["checkout", "--quiet", "wip/20-y"]);
        std::fs::write(clone.join("acme-20.txt"), "local\n").unwrap();
        git(&clone, &["add", "acme-20.txt"]);
        git(&clone, &["commit", "--quiet", "-m", "trabalho local"]);
        git(&clone, &["checkout", "--quiet", "--detach"]);
        commit(&seed, "develop", "base.txt", "base\n");
        let r = refresh_branch(&clone, "wip/20-y", "develop", false, &env_auth()).unwrap();
        assert_eq!(
            (r.published, r.aligned),
            (Published::FromLocal, AlignOutcome::Updated)
        );
        git(&seed, &["fetch", "--quiet", "origin"]);
        git(
            &seed,
            &["checkout", "--quiet", "-B", "y", "origin/wip/20-y"],
        );
        assert!(seed.join("acme-20.txt").exists());
        assert!(seed.join("base.txt").exists());

        // Local contida na base, sem nada no origin: nasce da base.
        git(&clone, &["branch", "wip/30-z", "origin/develop~1"]);
        let r = refresh_branch(&clone, "wip/30-z", "develop", false, &env_auth()).unwrap();
        assert_eq!(r.published, Published::FromBase);
        assert_eq!(remote_sha(&seed, "wip/30-z"), remote_sha(&seed, "develop"));
        assert!(refresh_branch(&clone, "-x", "develop", false, &env_auth()).is_err());
    }

    #[test]
    fn alinhamento_por_merge_e_por_rebase() {
        for strategy in [Strategy::Merge, Strategy::Rebase] {
            let (_t, seed, clone) = setup();
            ensure_remote_branch(&clone, "wip/autonoma", "develop", &env_auth()).unwrap();
            git(&seed, &["fetch", "--quiet", "origin"]);
            assert_eq!(
                align_branch(&clone, "wip/autonoma", "develop", strategy, &env_auth()).unwrap(),
                AlignOutcome::UpToDate
            );
            // Trabalho na wip (ACME-123) e na base, em arquivos diferentes.
            commit(&seed, "wip/autonoma", "acme-123.txt", "feito\n");
            commit(&seed, "develop", "base.txt", "base\n");
            let head_clone = git(&clone, &["rev-parse", "HEAD"]);
            assert_eq!(
                align_branch(&clone, "wip/autonoma", "develop", strategy, &env_auth()).unwrap(),
                AlignOutcome::Updated,
                "{strategy:?}"
            );
            git(&seed, &["fetch", "--quiet", "origin"]);
            git(
                &seed,
                &[
                    "merge-base",
                    "--is-ancestor",
                    "origin/develop",
                    "origin/wip/autonoma",
                ],
            );
            git(
                &seed,
                &["checkout", "--quiet", "-B", "x", "origin/wip/autonoma"],
            );
            assert!(seed.join("acme-123.txt").exists());
            assert!(seed.join("base.txt").exists());
            // A árvore de trabalho do clone não mudou, e o worktree
            // temporário sumiu.
            assert_eq!(git(&clone, &["rev-parse", "HEAD"]), head_clone);
            assert_eq!(crate::list_worktrees(&clone).unwrap().len(), 1);
        }
    }

    #[test]
    fn conflito_nao_envia_nada_e_lista_os_arquivos() {
        for strategy in [Strategy::Merge, Strategy::Rebase] {
            let (_t, seed, clone) = setup();
            ensure_remote_branch(&clone, "wip/autonoma", "develop", &env_auth()).unwrap();
            git(&seed, &["fetch", "--quiet", "origin"]);
            commit(&seed, "wip/autonoma", "app.txt", "da wip\n");
            commit(&seed, "develop", "app.txt", "da base\n");
            let before = remote_sha(&seed, "wip/autonoma");
            assert_eq!(
                align_branch(&clone, "wip/autonoma", "develop", strategy, &env_auth()).unwrap(),
                AlignOutcome::Conflict {
                    files: vec!["app.txt".into()]
                },
                "{strategy:?}"
            );
            assert_eq!(remote_sha(&seed, "wip/autonoma"), before);
            assert_eq!(crate::list_worktrees(&clone).unwrap().len(), 1);
        }
    }

    #[test]
    fn sem_a_branch_no_remoto_e_erro() {
        let (_t, _seed, clone) = setup();
        let e = align_branch(
            &clone,
            "wip/autonoma",
            "develop",
            Strategy::Merge,
            &env_auth(),
        )
        .unwrap_err();
        assert!(e.to_string().contains("não existe no remoto"), "{e}");
    }

    /// #481: a recusa de autenticação no fetch da branch sai como erro, e a
    /// referência local fica; não é "a branch não existe".
    #[test]
    fn autenticacao_recusada_nao_e_branch_inexistente() {
        let (t, _seed, clone) = setup();
        ensure_remote_branch(&clone, "wip/10-x", "develop", &env_auth()).unwrap();
        let tracking = "refs/remotes/origin/wip/10-x";
        assert!(ref_exists(&clone, tracking).unwrap());
        // Remoto que atende o primeiro acesso (a base) e recusa os outros.
        let script = t.path().join("remoto.sh");
        std::fs::write(
            &script,
            format!(
                "[ -e '{dir}/visto' ] && {{ echo \"fatal: Authentication failed for 'https://gitlab.example.com/'\" >&2; exit 1; }}\n\
                 : > '{dir}/visto'\nunset GIT_DIR\nexec git \"${{1#git-}}\" '{dir}/acme-web.git'\n",
                dir = t.path().display()
            ),
        )
        .unwrap();
        git(&clone, &["config", "protocol.ext.allow", "always"]);
        let url = format!("ext::sh {} %S", script.display());
        git(&clone, &["remote", "set-url", "origin", &url]);
        let e = ensure_remote_branch(&clone, "wip/10-x", "develop", &env_auth()).unwrap_err();
        assert!(e.is_auth(), "{e}");
        assert!(ref_exists(&clone, tracking).unwrap());
    }
}
