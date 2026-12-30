//! Credencial que o daemon dá ao git nas próprias operações de rede (#481).

use crate::{inherited_config_count, token_auth_envs, GitError};
use std::ffi::OsString;
use std::fmt;

/// Credencial de uma operação de rede do daemon. O padrão é nenhuma: vale a
/// do git do ambiente (credential helper ou chave SSH). Com token, o git leva
/// o cabeçalho do clone ([`token_auth_envs`]) só para o host da URL e só
/// naquele processo: nada vai ao `argv`, à URL nem ao `.git/config`, e, como
/// não passa pelos credential helpers, nenhum deles guarda o token.
#[derive(Clone, Default)]
pub struct RemoteAuth {
    envs: Vec<(OsString, OsString)>,
    /// O token e a forma dele no cabeçalho, para tirar das mensagens.
    hidden: Vec<String>,
}

impl RemoteAuth {
    /// O token para o host de `url`. `None` = token vazio ou URL que não é
    /// HTTPS (SSH usa a chave).
    pub fn token(url: &str, token: &str) -> Option<Self> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        let envs = token_auth_envs(url, token, inherited_config_count())?;
        let mut hidden = vec![token.to_string()];
        hidden.extend(
            envs.iter()
                .filter_map(|(_, v)| v.to_str()?.strip_prefix("Authorization: Basic "))
                .map(String::from),
        );
        Some(RemoteAuth { envs, hidden })
    }

    pub(crate) fn envs(&self) -> Vec<(OsString, OsString)> {
        self.envs.clone()
    }

    /// Tira o token da saída do git citada no erro (um `GIT_CURL_VERBOSE` no
    /// ambiente do daemon, por exemplo).
    pub(crate) fn redact(&self, e: GitError) -> GitError {
        match e {
            GitError::Failed { args, stderr } => GitError::Failed {
                args,
                stderr: self
                    .hidden
                    .iter()
                    .fold(stderr, |text, h| text.replace(h, "***")),
            },
            other => other,
        }
    }
}

impl fmt::Debug for RemoteAuth {
    /// Sem os valores.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteAuth")
            .field("token", &!self.hidden.is_empty())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://gitlab.example.com/acme/acme-web.git";

    #[test]
    fn so_https_com_token_vira_credencial() {
        assert!(RemoteAuth::token(URL, "tok-ficticio").is_some());
        assert!(RemoteAuth::token(URL, "  ").is_none());
        for url in [
            "git@gitlab.example.com:acme/acme-web.git",
            "ssh://git@gitlab.example.com/acme/acme-web.git",
            "http://gitlab.example.com/acme/acme-web.git",
        ] {
            assert!(RemoteAuth::token(url, "tok-ficticio").is_none(), "{url}");
        }
        assert!(RemoteAuth::default().envs().is_empty());
    }

    #[test]
    fn token_fora_do_debug_e_dos_erros() {
        let a = RemoteAuth::token(URL, "tok-ficticio").unwrap();
        assert_eq!(format!("{a:?}"), "RemoteAuth { token: true }");
        // base64("oauth2:tok-ficticio")
        let e = a.redact(GitError::Failed {
            args: "fetch".into(),
            stderr: "tok-ficticio e b2F1dGgyOnRvay1maWN0aWNpbw==".into(),
        });
        assert_eq!(e.to_string(), "git fetch falhou: *** e ***");
    }

    #[test]
    fn recusa_de_autenticacao_reconhecida() {
        let failed = |stderr: &str| GitError::Failed {
            args: "fetch".into(),
            stderr: stderr.into(),
        };
        for s in [
            "fatal: could not read Username for 'https://gitlab.example.com': terminal prompts disabled",
            "fatal: Authentication failed for 'https://gitlab.example.com/acme/acme-web.git/'",
            "fatal: unable to access 'https://gitlab.example.com/': The requested URL returned error: 403",
            "remote: The project you were looking for could not be found or you don't have permission to view it.",
        ] {
            assert!(failed(s).is_auth(), "{s}");
        }
        for s in [
            "fatal: couldn't find remote ref refs/heads/wip/x",
            "fatal: unable to access 'https://gitlab.example.com/': Could not resolve host",
            "git@gitlab.example.com: Permission denied (publickey).",
        ] {
            assert!(!failed(s).is_auth(), "{s}");
        }
    }
}
