//! Perfil do rastreador GitLab do guarda-corpo (épico #460, issue #465), para
//! sessões com `CTOWER_TRACKER=gitlab`. Soma-se ao de branch protegida e ao do
//! `glab mr merge` ([`super::glab`]). Como o perfil Jira, o Control Tower lê,
//! cria issues e comenta, sem editar nem mover: bloqueia edição, fechamento,
//! reabertura e exclusão, pede confirmação (`Verdict::Ask`) para criar issue
//! e libera leitura e nota. Como o resto do guarda-corpo, é uma barreira
//! contra erro, não contra adversário: o hook olha só o argv e não avalia o
//! `$(...)` do comando de credencial do agente.

use super::tokenize::split_segments;
use super::{skip_env_assignments, Verdict};

const MAX_DEPTH: u8 = 3;

/// Subcomandos de `glab issue` que mudam a issue (com os apelidos do glab):
/// edição, fechamento, reabertura, exclusão, inscrição e movimento no board.
const ISSUE_WRITES: &[&str] = &[
    "update",
    "edit",
    "close",
    "reopen",
    "delete",
    "remove",
    "subscribe",
    "unsubscribe",
    "board",
];

/// Veredito do perfil GitLab para um comando do shell.
pub fn check_gitlab_tracker(cmd: &str) -> Verdict {
    check_segments(cmd, 0)
}

fn check_segments(cmd: &str, depth: u8) -> Verdict {
    split_segments(cmd)
        .iter()
        .map(|seg| check_segment(seg, depth))
        .fold(Verdict::Allow, Verdict::max)
}

fn check_segment(words: &[String], depth: u8) -> Verdict {
    let words = skip_env_assignments(words);
    let words: Vec<&String> = words
        .iter()
        .skip_while(|w| {
            matches!(
                w.as_str(),
                "{" | "}" | "!" | "then" | "do" | "else" | "elif" | "if"
            )
        })
        .collect();
    let Some(first) = words.first() else {
        return Verdict::Allow;
    };
    let prog = first.rsplit('/').next().unwrap_or(first);
    let rest: Vec<String> = words[1..].iter().map(|w| w.to_string()).collect();
    match prog {
        "glab" => glab_verdict(&rest, false),
        "bash" | "sh" | "zsh" | "dash" if depth < MAX_DEPTH => {
            match rest
                .iter()
                .position(|w| w.starts_with('-') && w.ends_with('c'))
            {
                Some(i) => rest
                    .get(i + 1)
                    .map_or(Verdict::Allow, |inner| check_segments(inner, depth + 1)),
                None => Verdict::Allow,
            }
        }
        "sudo" | "env" | "command" | "exec" | "nohup" | "time" | "nice" if depth < MAX_DEPTH => {
            let rest: Vec<String> = rest
                .into_iter()
                .skip_while(|w| w.starts_with('-'))
                .collect();
            check_segment(&rest, depth + 1)
        }
        _ => Verdict::Allow,
    }
}

/// Argumentos posicionais do glab, pulando os valores das opções globais
/// (`-R/--repo`, `-g/--group`). As opções dos subcomandos vêm depois do
/// subcomando, então não atrapalham os dois primeiros.
fn positional(args: &[String]) -> Vec<&str> {
    let mut pos = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(a) = it.next() {
        match a {
            "-R" | "--repo" | "-g" | "--group" => {
                it.next();
            }
            _ if a.starts_with('-') => {}
            _ => pos.push(a),
        }
        if pos.first() == Some(&"api") {
            break;
        }
    }
    pos
}

/// Como [`check_gitlab_tracker`], com o perfil do gestor (spec do gestor
/// §10.2): o gestor também não comenta issues nem cria, edita, revisa ou
/// mescla MRs.
pub(crate) fn check_glab_gestor(args: &[String]) -> Verdict {
    glab_verdict(args, true)
}

/// Subcomandos de `glab mr` que o gestor não usa (escrita no MR).
const MR_WRITES: &[&str] = &[
    "create",
    "new",
    "update",
    "merge",
    "accept",
    "approve",
    "revoke",
    "close",
    "reopen",
    "rebase",
    "note",
    "comment",
    "delete",
    "subscribe",
    "unsubscribe",
];

fn glab_verdict(args: &[String], gestor: bool) -> Verdict {
    let pos = positional(args);
    let block = |what: &str| {
        Verdict::Block(format!(
            "`glab {what}` é bloqueado: o Control Tower não edita nem move issues no GitLab; \
             peça ao usuário para fazer isso no GitLab"
        ))
    };
    match (pos.first().copied(), pos.get(1).copied()) {
        (Some("issue"), Some("create" | "new")) => Verdict::Ask(
            "criar issue no GitLab exige o ok do usuário: confirme se você aprovou esta issue \
             na conversa"
                .into(),
        ),
        (Some("issue"), Some(s @ ("note" | "comment"))) if gestor => Verdict::Block(format!(
            "o gestor não comenta issues (`glab issue {s}`): proponha na conversa"
        )),
        (Some("issue"), Some(s)) if ISSUE_WRITES.contains(&s) => block(&format!("issue {s}")),
        (Some("mr"), Some(s)) if gestor && MR_WRITES.contains(&s) => Verdict::Block(format!(
            "o gestor não faz `glab mr {s}`: MRs não são criados, editados, revisados nem \
             mesclados por ele"
        )),
        (Some("api"), _) => {
            let i = args.iter().position(|a| a == "api").unwrap_or(0);
            api_verdict(&args[i + 1..])
        }
        _ => Verdict::Allow,
    }
}

/// `glab api` de escrita em issue: o caminho `.../issues` (criar) pede o ok e
/// `.../issues/<n>` (editar, fechar, apagar) bloqueia; as notas e as
/// discussões da issue passam. Escrita = método diferente de GET ou envio de
/// campos, formulário ou corpo (POST por padrão).
fn api_verdict(args: &[String]) -> Verdict {
    let mut method: Option<&str> = None;
    let mut writes = false;
    let mut paths: Vec<&str> = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(a) = it.next() {
        match a {
            "-X" | "--method" => method = it.next(),
            "-f" | "-F" | "--field" | "--raw-field" | "--input" | "--form" => {
                writes = true;
                it.next();
            }
            "-H" | "--header" | "--hostname" | "--placeholder" | "--output" => {
                it.next();
            }
            _ if a.starts_with("--method=") => method = a.split_once('=').map(|(_, v)| v),
            _ if a.starts_with("-X") => method = Some(&a[2..]),
            _ if a.starts_with("--field=")
                || a.starts_with("--raw-field=")
                || a.starts_with("--input=")
                || a.starts_with("--form=")
                || ((a.starts_with("-f") || a.starts_with("-F")) && a.len() > 2) =>
            {
                writes = true
            }
            _ if a.starts_with('-') => {}
            _ => paths.push(a),
        }
    }
    let non_get = method.is_some_and(|m| !m.eq_ignore_ascii_case("GET"));
    if !(non_get || writes) {
        return Verdict::Allow;
    }
    paths
        .iter()
        .map(|p| api_path_verdict(p))
        .fold(Verdict::Allow, Verdict::max)
}

fn api_path_verdict(path: &str) -> Verdict {
    let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    // `.../issues/<n>[/<resto>]`: nota e discussão são comentário, o resto
    // muda a issue.
    if let Some((_, after)) = path.rsplit_once("/issues/") {
        let tail = after.split_once('/').map_or("", |(_, t)| t);
        let comment = tail.starts_with("notes") || tail.starts_with("discussions");
        return if comment {
            Verdict::Allow
        } else {
            Verdict::Block("escrita em issue via `glab api` é bloqueada: o Control Tower não edita nem move issues no GitLab".into())
        };
    }
    if path.ends_with("/issues") {
        return Verdict::Ask(
            "criar issue no GitLab exige o ok do usuário: confirme se você aprovou esta issue \
             na conversa"
                .into(),
        );
    }
    Verdict::Allow
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = r#"GITLAB_HOST=gitlab.example.com GITLAB_TOKEN="$(pass show gitlab)""#;

    fn ask(cmd: &str) -> bool {
        matches!(check_gitlab_tracker(cmd), Verdict::Ask(_))
    }

    fn block(cmd: &str) -> bool {
        matches!(check_gitlab_tracker(cmd), Verdict::Block(_))
    }

    #[test]
    fn edicao_fechamento_e_exclusao_sao_bloqueados() {
        for cmd in [
            "glab issue update 5 --label bug",
            "glab issue close 5",
            "glab issue reopen 5",
            "glab issue delete 5",
            "glab issue subscribe 5",
            "glab issue board create",
            "glab -R acme/web issue close 5",
            "glab issue -R acme/web update 5 -t x",
            &format!("{TOKEN} glab issue update 5 -m v1"),
            "bash -c 'glab issue close 5'",
            "env FOO=1 glab issue reopen 5",
            "git push && glab issue close 5",
            "/usr/bin/glab issue update 5",
        ] {
            assert!(block(cmd), "{cmd}");
        }
    }

    #[test]
    fn criar_issue_pede_confirmacao() {
        for cmd in [
            "glab issue create -t 'Nova' -d 'corpo' -R acme/web",
            "glab issue new -t x",
            &format!("{TOKEN} glab issue create -t x"),
            "glab api -X POST projects/acme%2Fweb/issues -f title=x",
            "glab api projects/acme%2Fweb/issues -f title=x",
        ] {
            assert!(ask(cmd), "{cmd}");
        }
        // Criar e fechar no mesmo comando: o bloqueio vence.
        assert!(block("glab issue create -t x && glab issue close 5"));
    }

    #[test]
    fn api_de_escrita_na_issue_bloqueia() {
        for cmd in [
            "glab api -X PUT projects/acme%2Fweb/issues/5 -f state_event=close",
            "glab api projects/acme%2Fweb/issues/5 --method DELETE",
            "glab api projects/acme%2Fweb/issues/5 -f labels=bug",
            "glab api -XPUT projects/1/issues/5/reorder",
        ] {
            assert!(block(cmd), "{cmd}");
        }
    }

    #[test]
    fn leitura_e_nota_passam() {
        for cmd in [
            "glab issue view 5",
            "glab issue view 5 --comments",
            "glab issue list --label bug",
            "glab issue note 5 -m 'feito'",
            &format!("{TOKEN} glab issue view 5 -R acme/web"),
            "glab api projects/acme%2Fweb/issues/5",
            "glab api -X GET projects/acme%2Fweb/issues",
            "glab api projects/acme%2Fweb/issues/5/notes -f body=oi",
            "glab api -X POST projects/1/issues/5/discussions -f body=oi",
            "glab mr create -d 'Closes #5'",
            "glab mr view 3",
            "echo glab issue close 5",
            "git commit -m 'glab issue close'",
            "gh issue close 5",
        ] {
            assert_eq!(check_gitlab_tracker(cmd), Verdict::Allow, "{cmd}");
        }
    }

    #[test]
    fn gestor_nao_comenta_nem_mexe_em_mr() {
        let g = |cmd: &str| {
            let args: Vec<String> = cmd.split(' ').skip(1).map(String::from).collect();
            check_glab_gestor(&args)
        };
        assert_eq!(g("glab issue view 5"), Verdict::Allow);
        assert_eq!(g("glab mr view 5"), Verdict::Allow);
        assert_eq!(g("glab mr list"), Verdict::Allow);
        assert!(matches!(g("glab issue create -t x"), Verdict::Ask(_)));
        for cmd in [
            "glab issue note 5 -m oi",
            "glab issue close 5",
            "glab mr create -t x",
            "glab mr merge 5",
            "glab mr approve 5",
            "glab -R acme/web mr note 5 -m oi",
        ] {
            assert!(matches!(g(cmd), Verdict::Block(_)), "{cmd}");
        }
    }
}
