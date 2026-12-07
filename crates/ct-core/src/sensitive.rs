//! Caminhos sensíveis do projeto (#127, épico #135): o PR que altera algum
//! deles ganha um aviso na revisão. Aqui ficam a validação da lista e a
//! regra pura de casamento; a lista fica no cadastro do projeto no hub
//! (`HubProject.sensitive_paths`), que lê os arquivos do PR.
//!
//! Cada entrada é um caminho relativo à raiz do repositório, sem curinga:
//! casa com o arquivo de mesmo nome e com tudo abaixo da pasta. Com `/` no
//! fim, só com a pasta.

/// Máximo de entradas na lista.
pub const SENSITIVE_PATHS_MAX: usize = 100;

/// Lista padrão do próprio Control Tower: CI, varredura de segredos,
/// provisionamento, atualizadores, guarda-corpo e release.
const CTOWER_DEFAULT: &[&str] = &[
    ".github/workflows/",
    ".gitleaks.toml",
    ".gitleaksignore",
    "scripts/segredos.sh",
    "scripts/provision/",
    "crates/ct-update/",
    "crates/ct-server/src/update.rs",
    "crates/ctower/src/update.rs",
    "crates/cthubd/src/update.rs",
    "ui/src-tauri/src/updater.rs",
    "ui/src-tauri/tauri.updater.conf.json",
    "crates/ct-core/src/guard/",
    "release-please-config.json",
];

/// Lista de um projeto que nunca a configurou: a do Control Tower no
/// repositório dele, vazia (aviso desligado) nos outros.
pub fn default_sensitive_paths(owner: &str, repo: &str) -> Vec<String> {
    if owner.eq_ignore_ascii_case("deep-ion-ai") && repo.eq_ignore_ascii_case("ctower-agents") {
        CTOWER_DEFAULT.iter().map(|p| p.to_string()).collect()
    } else {
        vec![]
    }
}

/// A lista pronta para gravar: sem espaços nas pontas, `./` no começo,
/// linhas vazias nem repetidas. Recusa o que nunca casaria com um arquivo.
pub fn normalize_sensitive_paths(paths: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for raw in paths {
        let p = raw.trim();
        let p = p.strip_prefix("./").unwrap_or(p);
        if p.is_empty() {
            continue;
        }
        let refuse = |why: &str| Err(format!("caminho sensível {p:?}: {why}"));
        if p.starts_with('/') || p.contains('\\') {
            return refuse("use o caminho relativo à raiz do repositório, com /");
        }
        if p.contains('*') {
            return refuse("não há curinga; use a pasta (ex.: .github/workflows/)");
        }
        if p.strip_suffix('/')
            .unwrap_or(p)
            .split('/')
            .any(|s| matches!(s, "" | "." | ".."))
        {
            return refuse("segmento vazio, \".\" ou \"..\"");
        }
        if !out.iter().any(|o| o == p) {
            out.push(p.to_string());
        }
    }
    if out.len() > SENSITIVE_PATHS_MAX {
        return Err(format!(
            "caminhos sensíveis: no máximo {SENSITIVE_PATHS_MAX}"
        ));
    }
    Ok(out)
}

/// O arquivo `file` está na lista.
pub fn is_sensitive(paths: &[String], file: &str) -> bool {
    paths.iter().any(|p| match file.strip_prefix(p.as_str()) {
        Some(rest) => p.ends_with('/') || rest.is_empty() || rest.starts_with('/'),
        None => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn casa_arquivo_e_pasta_sem_casar_prefixo_do_nome() {
        let l = v(&[".github/workflows/", "scripts", "release.json"]);
        for f in [".github/workflows/ci.yml", "scripts/a/b.sh", "release.json"] {
            assert!(is_sensitive(&l, f), "{f}");
        }
        for f in [
            ".github/CODEOWNERS",
            "scripts2/a.sh",
            "release.json5",
            "docs/release.json",
        ] {
            assert!(!is_sensitive(&l, f), "{f}");
        }
        assert!(!is_sensitive(&[], "scripts/a"));
    }

    #[test]
    fn normaliza_e_recusa_o_que_nunca_casa() {
        assert_eq!(
            normalize_sensitive_paths(&v(&[" ./a/ ", "", "a/", "b.rs"])).unwrap(),
            ["a/", "b.rs"]
        );
        for ruim in ["/etc", "a/*.yml", "../a", "a//b", "a\\b", "a/./b"] {
            assert!(normalize_sensitive_paths(&v(&[ruim])).is_err(), "{ruim}");
        }
        let muitos: Vec<String> = (0..=SENSITIVE_PATHS_MAX).map(|i| i.to_string()).collect();
        assert!(normalize_sensitive_paths(&muitos).is_err());
    }

    #[test]
    fn padrao_so_no_repositorio_do_control_tower() {
        let l = default_sensitive_paths("Deep-Ion-AI", "ctower-agents");
        assert!(is_sensitive(&l, ".github/workflows/ci.yml"));
        assert!(is_sensitive(&l, "crates/ct-core/src/guard/mod.rs"));
        assert!(is_sensitive(&l, ".gitleaks.toml"));
        assert_eq!(normalize_sensitive_paths(&l).unwrap(), l);
        assert!(default_sensitive_paths("acme", "acme-web").is_empty());
    }
}
