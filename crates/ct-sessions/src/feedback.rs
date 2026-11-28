//! "Enviar ao agente" (#132, épico #136): o pedido com os checks falhos e
//! as threads de review do PR, montado e revisado pela pessoa na UI, vai à
//! sessão do work item. Na sessão viva, por colagem no PTY
//! (`session.feedback`); sem ela, como o `prompt` do `session.resume` ou do
//! `session.start` (com o mesmo resumo em `feedback`). Nos três casos o
//! work item ganha o evento [`PR_FEEDBACK_SENT`] com o resumo do que foi:
//! PRs, nomes dos checks e as threads. O texto (com o trecho do log e os
//! comentários) nunca vai ao ledger, só o tamanho.

use crate::remote::sanitize_continue_text;
use crate::{Result, Sessions, SessionsError};
use ct_ledger::{NewEvent, Session};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

/// Evento do work item a cada envio ao agente.
pub const PR_FEEDBACK_SENT: &str = "pr_feedback_sent";

/// Tamanho máximo (bytes) do pedido, depois da limpeza: os trechos de log
/// já chegam cortados pela UI.
pub const FEEDBACK_TEXT_MAX_BYTES: usize = 32 * 1024;

/// Limites do resumo, que vai inteiro ao ledger.
const MAX_PRS: usize = 20;
const MAX_CHECKS: usize = 50;
const MAX_THREADS: usize = 100;
const MAX_FIELD: usize = 300;

/// Início e fim da colagem (bracketed paste): o pedido de várias linhas
/// chega inteiro ao Claude Code, e só o Enter do fim o envia.
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
/// Espera entre o fim da colagem e o Enter.
const ENTER_PAUSE: Duration = Duration::from_millis(150);

/// Uma thread de review que foi no pedido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FeedbackThread {
    /// Id da thread no espelho (o do GitHub).
    pub id: String,
    pub pr: i64,
    pub path: String,
    /// `null` = comentário do arquivo inteiro.
    pub line: Option<i64>,
    pub author: String,
    /// Autor de fora do projeto, marcado pela pessoa.
    #[serde(default)]
    pub external: bool,
}

/// Um check falho que foi no pedido (só o nome; o log não vai ao ledger).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FeedbackCheck {
    pub pr: i64,
    pub name: String,
    /// O pedido levou um trecho do log deste check.
    #[serde(default)]
    pub log: bool,
}

/// Resumo do que foi no pedido ao agente (parâmetro `sent` do
/// `session.feedback` e `feedback` do `session.resume`/`session.start`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FeedbackSent {
    #[serde(default)]
    pub prs: Vec<i64>,
    #[serde(default)]
    pub checks: Vec<FeedbackCheck>,
    #[serde(default)]
    pub threads: Vec<FeedbackThread>,
    /// A pessoa mudou o texto montado antes de enviar.
    #[serde(default)]
    pub edited: bool,
}

/// Como o pedido chegou à sessão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackVia {
    /// Colado na sessão viva.
    Input,
    /// Prompt da sessão retomada.
    Resume,
    /// Prompt da sessão nova.
    Start,
}

impl FeedbackVia {
    fn as_str(self) -> &'static str {
        match self {
            FeedbackVia::Input => "input",
            FeedbackVia::Resume => "resume",
            FeedbackVia::Start => "start",
        }
    }
}

impl FeedbackSent {
    /// Confere os limites do resumo (que vai inteiro ao ledger).
    pub fn validate(&self) -> Result<()> {
        let bad = |m: String| Err(SessionsError::Invalid(m));
        if self.checks.is_empty() && self.threads.is_empty() {
            return bad("o envio ao agente precisa de um check ou de uma thread".into());
        }
        if self.prs.len() > MAX_PRS
            || self.checks.len() > MAX_CHECKS
            || self.threads.len() > MAX_THREADS
        {
            return bad(format!(
                "resumo do envio grande demais (máximo {MAX_PRS} PRs, {MAX_CHECKS} checks e \
                 {MAX_THREADS} threads)"
            ));
        }
        let long = self.checks.iter().any(|c| c.name.len() > MAX_FIELD)
            || self.threads.iter().any(|t| {
                t.id.len() > MAX_FIELD || t.path.len() > MAX_FIELD || t.author.len() > MAX_FIELD
            });
        if long {
            return bad(format!(
                "campo do resumo do envio com mais de {MAX_FIELD} bytes"
            ));
        }
        Ok(())
    }

    /// "PR #12 · 2 checks · 3 threads (1 externa)", para a linha do tempo.
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.prs.is_empty() {
            let prs: Vec<String> = self.prs.iter().map(|n| format!("#{n}")).collect();
            parts.push(format!("PR {}", prs.join(", ")));
        }
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        if !self.checks.is_empty() {
            parts.push(plural(self.checks.len(), "check", "checks"));
        }
        if !self.threads.is_empty() {
            let ext = self.threads.iter().filter(|t| t.external).count();
            let mut s = plural(self.threads.len(), "thread", "threads");
            if ext > 0 {
                s.push_str(&format!(" ({})", plural(ext, "externa", "externas")));
            }
            parts.push(s);
        }
        parts.join(" · ")
    }
}

/// Limpa e confere o texto do pedido: sem caracteres de controle (o ESC das
/// sequências do terminal, inclusive; `\r` vira quebra de linha), não vazio
/// e até [`FEEDBACK_TEXT_MAX_BYTES`].
pub fn feedback_text(text: &str) -> Result<String> {
    let clean = sanitize_continue_text(text);
    if clean.trim().is_empty() {
        return Err(SessionsError::Invalid("pedido ao agente vazio".into()));
    }
    if clean.len() > FEEDBACK_TEXT_MAX_BYTES {
        return Err(SessionsError::Invalid(format!(
            "pedido ao agente com {} bytes (máximo {FEEDBACK_TEXT_MAX_BYTES})",
            clean.len()
        )));
    }
    Ok(clean)
}

impl Sessions {
    /// `session.feedback`: cola o pedido na sessão viva `session_id` e dá
    /// Enter; grava [`PR_FEEDBACK_SENT`] com o resumo `sent`.
    pub fn send_feedback(&self, session_id: &str, text: &str, sent: &FeedbackSent) -> Result<()> {
        sent.validate()?;
        let clean = feedback_text(text)?;
        let s = self.ledger().get_session(session_id)?;
        let pty = match self.pty(session_id) {
            Some(p) if s.state.is_live() => p,
            _ => {
                return Err(SessionsError::Invalid(format!(
                    "sessão {session_id} não está rodando neste daemon"
                )))
            }
        };
        let mut bytes = PASTE_START.to_vec();
        bytes.extend_from_slice(clean.as_bytes());
        bytes.extend_from_slice(PASTE_END);
        pty.write(&bytes)?;
        std::thread::sleep(ENTER_PAUSE);
        pty.write(b"\r")?;
        self.note_feedback(&s, FeedbackVia::Input, clean.len(), sent)
    }

    /// Grava [`PR_FEEDBACK_SENT`] no work item da sessão `s`, que recebeu o
    /// pedido (de `text_bytes`) por `via`.
    pub fn note_feedback(
        &self,
        s: &Session,
        via: FeedbackVia,
        text_bytes: usize,
        sent: &FeedbackSent,
    ) -> Result<()> {
        let l = self.ledger();
        let wi = l.get_work_item(s.work_item_id)?;
        l.append_event(NewEvent {
            project_id: wi.project_id,
            work_item_id: Some(wi.id),
            session_id: Some(&s.id),
            kind: PR_FEEDBACK_SENT,
            payload: json!({
                "via": via.as_str(),
                "summary": sent.summary(),
                "edited": sent.edited,
                "text_bytes": text_bytes,
                "prs": sent.prs,
                "checks": sent.checks,
                "threads": sent.threads,
            }),
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use ct_core::SessionState;
    use std::time::Instant;

    fn sent() -> FeedbackSent {
        FeedbackSent {
            prs: vec![12],
            checks: vec![FeedbackCheck {
                pr: 12,
                name: "ci / test".into(),
                log: true,
            }],
            threads: vec![
                FeedbackThread {
                    id: "T1".into(),
                    pr: 12,
                    path: "src/a.rs".into(),
                    line: Some(3),
                    author: "fulano".into(),
                    external: false,
                },
                FeedbackThread {
                    id: "T2".into(),
                    pr: 12,
                    path: "src/b.rs".into(),
                    line: None,
                    author: "beltrano".into(),
                    external: true,
                },
            ],
            edited: true,
        }
    }

    #[test]
    fn resumo_para_a_linha_do_tempo() {
        assert_eq!(sent().summary(), "PR #12 · 1 check · 2 threads (1 externa)");
        let only = FeedbackSent {
            threads: vec![sent().threads[0].clone()],
            ..FeedbackSent::default()
        };
        assert_eq!(only.summary(), "1 thread");
    }

    #[test]
    fn resumo_vazio_ou_grande_recusado() {
        assert!(FeedbackSent::default().validate().is_err());
        let mut big = sent();
        big.checks[0].name = "x".repeat(MAX_FIELD + 1);
        assert!(big.validate().is_err());
        let mut many = sent();
        many.threads = vec![sent().threads[0].clone(); MAX_THREADS + 1];
        assert!(many.validate().is_err());
        assert!(sent().validate().is_ok());
    }

    #[test]
    fn texto_limpo_e_com_limite() {
        assert_eq!(feedback_text("a\r\nb\u{1b}[201~c").unwrap(), "a\nb[201~c");
        assert!(feedback_text(" \u{1b} \n").is_err());
        assert!(feedback_text(&"x".repeat(FEEDBACK_TEXT_MAX_BYTES + 1)).is_err());
    }

    /// O pedido chega colado (com os marcadores e sem os de dentro) ao PTY
    /// da sessão viva, e o evento leva o resumo, nunca o texto.
    #[test]
    fn envia_por_colagem_e_grava_o_evento() {
        let env = TestEnv::new(FakeClaude::script(
            "read a; read b; printf '%s|%s' \"$a\" \"$b\" > \"$out.cmd\"; sleep 30",
        ));
        let s = env.sessions.start(env.request(21, "Com PR")).unwrap();
        env.wait_fake_output(&s.id);
        env.sessions
            .send_feedback(&s.id, "linha 1 segredo-do-log\n\u{1b}[201~linha 2", &sent())
            .unwrap();
        let cmd = env.fake_output_path(&s.id).with_extension("txt.cmd");
        let deadline = Instant::now() + T;
        while std::fs::read_to_string(&cmd).map_or(true, |c| c.is_empty()) {
            assert!(Instant::now() < deadline, "pedido não chegou ao PTY");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            std::fs::read_to_string(&cmd).unwrap(),
            "\u{1b}[200~linha 1 segredo-do-log|[201~linha 2\u{1b}[201~"
        );
        let ev = env
            .sessions
            .ledger()
            .list_events_of_kind(s.work_item_id, PR_FEEDBACK_SENT)
            .unwrap();
        assert_eq!(ev.len(), 1);
        let p = &ev[0].payload;
        assert_eq!(p["via"], "input");
        assert_eq!(p["summary"], "PR #12 · 1 check · 2 threads (1 externa)");
        assert_eq!(p["checks"][0]["name"], "ci / test");
        assert_eq!(p["threads"][1]["path"], "src/b.rs");
        assert_eq!(
            p["text_bytes"],
            "linha 1 segredo-do-log\n[201~linha 2".len()
        );
        assert!(!p.to_string().contains("segredo-do-log"), "{p}");
        assert_eq!(ev[0].session_id.as_deref(), Some(s.id.as_str()));

        env.sessions.kill(&s.id).ok();
        env.wait_state(&s.id, SessionState::Exited);
        assert!(matches!(
            env.sessions.send_feedback(&s.id, "x", &sent()),
            Err(SessionsError::Invalid(_))
        ));
        assert_eq!(
            env.sessions
                .ledger()
                .list_events_of_kind(s.work_item_id, PR_FEEDBACK_SENT)
                .unwrap()
                .len(),
            1
        );
    }
}
