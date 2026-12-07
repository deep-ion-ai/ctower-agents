//! `hub.projects.rename` (#423): troca o repositório de um projeto GitHub já
//! cadastrado. Confere no GitHub que é o mesmo repositório e muda, de uma
//! vez, o `hub.db` ([`ct_hub_store::Hub::rename_project`]), o escopo dos
//! secrets e a pasta de docs; se uma parte falha, as outras voltam.

use crate::HubState;
use ct_core::docs::project_docs_dir_name;
use ct_hub_store::ProjectRenamed;
use ct_secrets::Scope;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Síncrono: chame fora do runtime e sem o lock do hub.
pub(crate) fn rename(
    st: &HubState,
    owner: &str,
    repo: &str,
    new_owner: &str,
    new_repo: &str,
) -> Result<ProjectRenamed, String> {
    let cur = st
        .hub
        .lock()
        .find_project(owner, repo)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("projeto {owner}/{repo} não está no hub"))?;
    if cur.tracker.jira().is_some() || cur.forge.gitlab().is_some() {
        return Err("a troca de repositório é só para projetos GitHub + GitHub".into());
    }
    let scope = |o: &str, r: &str| Scope::project(o, r).map_err(|e| e.to_string());
    // Também barra o que não é nome de repositório antes de montar a URL.
    scope(new_owner, new_repo)?;
    let gh = st.github.clone().ok_or(
        "integração com o GitHub desativada: o hub não consegue conferir o repositório novo",
    )?;
    let (new_owner, new_repo) = gh.same_repo(&cur, new_owner.trim(), new_repo.trim())?;
    let from = scope(&cur.gh_owner, &cur.gh_repo)?;
    let to = scope(&new_owner, &new_repo)?;
    let docs_dir = st.docs_dir.as_deref().map(PathBuf::from);

    // Ordem dos locks: o store de secrets antes do hub.
    let mut store = st.secrets.as_ref().map(|s| s.store());
    let (mut moved_docs, mut undo_secrets) = (None, None);
    let result =
        st.hub
            .lock()
            .rename_project(&cur.gh_owner, &cur.gh_repo, &new_owner, &new_repo, |rev| {
                if let Some(root) = &docs_dir {
                    moved_docs = move_docs(
                        root,
                        &project_docs_dir_name(&cur.gh_owner, &cur.gh_repo),
                        &project_docs_dir_name(&new_owner, &new_repo),
                    )?;
                }
                if let Some(store) = store.as_mut() {
                    undo_secrets = store
                        .move_scope(&from, &to, rev)
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            });
    let mut renamed = match result {
        Ok(r) => r,
        Err(e) => {
            if let Some((from, to)) = moved_docs {
                if let Err(e) = std::fs::rename(&to, &from) {
                    tracing::error!(
                        "docs: {} não voltou a {}: {e}",
                        to.display(),
                        from.display()
                    );
                }
            }
            if let (Some(store), Some(before)) = (store.as_mut(), undo_secrets) {
                if let Err(e) = store.undo(before) {
                    tracing::error!("secrets: escopo não voltou ao nome anterior: {e}");
                }
            }
            return Err(e.to_string());
        }
    };
    if let (Some(s), Some(store), true) = (&st.secrets, &store, undo_secrets.is_some()) {
        s.snapshot_after_change(store);
    }
    drop(store);
    if docs_dir.is_none() && cur.docs.enabled {
        renamed.docs_note = Some(format!(
            "o hub não tem docs_dir: se os ambientes usam docs_root, renomeie a pasta {} para {}",
            project_docs_dir_name(&cur.gh_owner, &cur.gh_repo),
            project_docs_dir_name(&new_owner, &new_repo)
        ));
    }
    tracing::warn!(
        "projeto {} passou ao repositório {new_owner}/{new_repo} (config_rev {})",
        renamed.previous,
        renamed.rev
    );
    // Relê o espelho (links das issues e dos PRs) sem esperar o ciclo.
    let key = ct_ledger::project_key(&new_owner, &new_repo);
    std::thread::spawn(move || {
        if let Err(e) = gh.merge_seen(&[key]) {
            tracing::warn!("github: sync depois da troca de repositório falhou: {e}");
        }
    });
    Ok(renamed)
}

/// Renomeia a pasta de docs `root/from` para `root/to`. Recusa se o destino
/// tem algum arquivo; pastas vazias no destino saem. Sem pasta de origem,
/// nada a fazer. Devolve os dois caminhos, se renomeou.
fn move_docs(root: &Path, from: &str, to: &str) -> Result<Option<(PathBuf, PathBuf)>, String> {
    if from == to {
        return Ok(None);
    }
    let fail = |p: &Path, e: io::Error| format!("pasta de docs {}: {e}", p.display());
    std::fs::read_dir(root).map_err(|e| fail(root, e))?;
    let (from, to) = (root.join(from), root.join(to));
    let meta = |p: &Path| match std::fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(fail(p, e)),
    };
    let (src, dst) = (meta(&from)?, meta(&to)?);
    // Num disco que não diferencia maiúsculas, as duas podem ser a mesma.
    let same = matches!((&src, &dst), (Some(a), Some(b))
        if (a.dev(), a.ino()) == (b.dev(), b.ino()));
    if dst.is_some() && !same {
        if has_files(&to).map_err(|e| fail(&to, e))? {
            return Err(format!(
                "a pasta de docs {} já existe com arquivos: mova ou apague o conteúdo dela antes \
                 da troca",
                to.display()
            ));
        }
        if src.is_some() {
            remove_empty_dirs(&to).map_err(|e| fail(&to, e))?;
        }
    }
    if src.is_none() {
        return Ok(None);
    }
    std::fs::rename(&from, &to).map_err(|e| fail(&from, e))?;
    Ok(Some((from, to)))
}

/// Há algo além de pastas em `dir`? O próprio `dir` não ser pasta conta.
fn has_files(dir: &Path) -> io::Result<bool> {
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Ok(true);
    }
    for e in std::fs::read_dir(dir)? {
        if has_files(&e?.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Apaga uma árvore só de pastas; um arquivo que apareça no meio faz falhar.
fn remove_empty_dirs(dir: &Path) -> io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        remove_empty_dirs(&e?.path())?;
    }
    std::fs::remove_dir(dir)
}
