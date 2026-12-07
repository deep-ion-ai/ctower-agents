//! Arquivos alterados por PR (#127), para o aviso de caminhos sensíveis:
//! `GET /repos/{owner}/{repo}/pulls/{n}/files`, com ETag. Como nas reviews
//! (#130), só são lidos os PRs que mudaram (`updated_at`) desde a última
//! leitura; quem chama escolhe os alvos e grava o resultado.

use crate::{Fetched, GhClient, GhError};
use serde_json::Value;
use std::collections::BTreeSet;

/// O GitHub lista no máximo estes arquivos por PR; o resto fica de fora.
pub const MAX_PR_FILES: usize = 3000;

const PER_PAGE: usize = 100;

/// PR a ler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesTarget {
    pub number: i64,
    /// `updated_at` do PR no espelho.
    pub updated_at: i64,
    /// ETag da última leitura, se houver.
    pub etag: Option<String>,
}

/// Lista lida de um PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesList {
    /// Caminhos alterados, em ordem; no arquivo renomeado, o antigo também.
    pub files: Vec<String>,
    /// O PR passa de [`MAX_PR_FILES`]: a lista está incompleta.
    pub truncated: bool,
    pub etag: Option<String>,
}

/// Resultado da leitura de um PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrFiles {
    pub number: i64,
    pub pr_updated_at: i64,
    /// `None` = `304`: vale a lista já gravada.
    pub list: Option<FilesList>,
}

pub fn pr_files_path(owner: &str, repo: &str, number: i64) -> String {
    format!("/repos/{owner}/{repo}/pulls/{number}/files?per_page={PER_PAGE}")
}

/// Lê os arquivos de cada alvo. Um PR inexistente (`404`) é pulado; outro
/// erro interrompe a leitura. Volta o que foi lido e o último erro, para o
/// log; o que faltou fica para o próximo ciclo.
pub fn fetch_files(
    api: &GhClient,
    owner: &str,
    repo: &str,
    targets: &[FilesTarget],
) -> (Vec<PrFiles>, Option<GhError>) {
    let mut out = Vec::new();
    let mut err = None;
    for t in targets {
        match api.get_all(&pr_files_path(owner, repo, t.number), t.etag.as_deref()) {
            Ok(r) => out.push(PrFiles {
                number: t.number,
                pr_updated_at: t.updated_at,
                list: match r {
                    Fetched::NotModified => None,
                    Fetched::Modified { body, etag } => Some(files_list(&body, etag)),
                },
            }),
            Err(e @ GhError::Http { status: 404, .. }) => err = Some(e),
            Err(e) => return (out, Some(e)),
        }
    }
    (out, err)
}

fn files_list(body: &[Value], etag: Option<String>) -> FilesList {
    let files: BTreeSet<&str> = body
        .iter()
        .flat_map(|f| [f.get("filename"), f.get("previous_filename")])
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    FilesList {
        files: files.into_iter().map(String::from).collect(),
        truncated: body.len() >= MAX_PR_FILES,
        // O ETag é só o da primeira página: com mais de uma, um `304`
        // esconderia a mudança nas outras.
        etag: etag.filter(|_| body.len() < PER_PAGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{fake_gh, FakeGitHub, FAKE_GH_TOKEN_TIMEOUT};
    use crate::GhConfig;
    use serde_json::json;

    fn alvo(number: i64, etag: Option<String>) -> FilesTarget {
        FilesTarget {
            number,
            updated_at: 5,
            etag,
        }
    }

    #[test]
    fn le_com_etag_pula_o_404_e_inclui_o_nome_antigo() {
        let d = tempfile::tempdir().unwrap();
        let gh = FakeGitHub::start("tok");
        let bin = fake_gh(d.path(), "tok");
        let c = GhClient::new(
            GhConfig::new(&gh.url(), bin.to_str().unwrap())
                .with_token_timeout(FAKE_GH_TOKEN_TIMEOUT),
        );
        gh.set(
            &pr_files_path("acme", "acme-web", 7),
            json!([{ "filename": "src/b.rs", "previous_filename": "src/a.rs" }]),
        );
        let (got, err) = fetch_files(&c, "acme", "acme-web", &[alvo(6, None), alvo(7, None)]);
        assert!(matches!(err, Some(GhError::Http { status: 404, .. })));
        let list = got[0].list.clone().unwrap();
        assert_eq!(list.files, ["src/a.rs", "src/b.rs"]);
        assert!(!list.truncated && list.etag.is_some());
        let (got, err) = fetch_files(&c, "acme", "acme-web", &[alvo(7, list.etag)]);
        assert!(err.is_none());
        assert_eq!(got[0].list, None, "304");
    }

    #[test]
    fn lista_paginada_fica_sem_etag_e_a_do_limite_incompleta() {
        let body = |n: usize| -> Vec<Value> {
            (0..n)
                .map(|i| json!({ "filename": format!("f{i}") }))
                .collect()
        };
        let l = files_list(&body(99), Some("e".into()));
        assert_eq!((l.etag.as_deref(), l.truncated), (Some("e"), false));
        let l = files_list(&body(100), Some("e".into()));
        assert_eq!((l.etag, l.truncated), (None, false));
        assert!(files_list(&body(MAX_PR_FILES), None).truncated);
    }
}
