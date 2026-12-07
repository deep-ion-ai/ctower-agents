//! Ideias das Discussions (#128, épico #135): as discussions abertas da
//! categoria "Ideias", com os votos, e as escritas da decisão do usuário:
//! criar a issue, comentar na discussion e fechá-la. A API REST não tem
//! Discussions: a leitura e as escritas nelas são por GraphQL.

use crate::{time, GhClient, GhError};
use serde_json::{json, Value};

/// Slugs da categoria: a padrão do GitHub e a traduzida.
const CATEGORY_SLUGS: [&str; 2] = ["ideas", "ideias"];

/// Páginas de 100 ideias abertas lidas por projeto, no máximo.
pub const MAX_PAGES: usize = 3;

/// Trecho do texto guardado para a lista, em caracteres.
const EXCERPT_CHARS: usize = 300;

const CATEGORIES: &str = r#"
query($owner: String!, $repo: String!, $categories: Int!) {
  repository(owner: $owner, name: $repo) {
    discussionCategories(first: $categories) { nodes { id slug } }
  }
}"#;

const IDEAS: &str = r#"
query($owner: String!, $repo: String!, $category: ID!, $cursor: String) {
  repository(owner: $owner, name: $repo) {
    discussions(first: 100, after: $cursor, categoryId: $category, states: [OPEN],
                orderBy: { field: UPDATED_AT, direction: DESC }) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number title url bodyText upvoteCount stateReason createdAt
        author { login }
        comments { totalCount }
      }
    }
  }
}"#;

const IDEA: &str = r#"
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    discussion(number: $number) { id title body closed }
  }
}"#;

const COMMENT: &str = r#"
mutation($discussion: ID!, $comment: String!) {
  addDiscussionComment(input: { discussionId: $discussion, body: $comment }) { comment { id } }
}"#;

// Não há motivo "recusada" no GitHub; OUTDATED é o mais próximo.
const CLOSE: &str = r#"
mutation($discussion: ID!, $reason: DiscussionCloseReason!) {
  closeDiscussion(input: { discussionId: $discussion, reason: $reason }) { discussion { id } }
}"#;

/// Discussion aberta da categoria.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idea {
    pub number: i64,
    pub title: String,
    pub url: String,
    /// `None` = conta apagada.
    pub author: Option<String>,
    /// Começo do texto, sem formatação.
    pub excerpt: String,
    pub votes: i64,
    pub comments: i64,
    pub created_at: i64,
    /// Já foi fechada e voltou a abrir.
    pub reopened: bool,
}

/// Leitura das ideias de um repositório.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ideas {
    pub open: Vec<Idea>,
    /// Há mais que [`MAX_PAGES`] páginas: a ausência na lista não quer dizer
    /// que a ideia foi fechada.
    pub truncated: bool,
    /// Por que o token não pode decidir; `None` = pode, até onde dá para
    /// saber sem escrever.
    pub blocked: Option<String>,
}

/// Uma discussion lida na hora.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaText {
    pub node_id: String,
    pub title: String,
    /// Markdown.
    pub body: String,
    pub closed: bool,
}

/// Issue criada de uma ideia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIssue {
    pub number: i64,
    pub url: String,
    /// O GitHub criou a issue com o rótulo pedido (ou nenhum foi pedido).
    pub labeled: bool,
}

/// Lê as ideias abertas e se o token pode decidi-las. Repositório sem
/// Discussions ou sem a categoria: nenhuma ideia.
pub fn fetch(api: &GhClient, owner: &str, repo: &str) -> Result<Ideas, GhError> {
    let (info, scopes) = api.get_with_scopes(&format!("/repos/{owner}/{repo}"))?;
    // O nome de hoje: o GraphQL não redireciona (#423).
    let text = |p: &str| info.pointer(p).and_then(Value::as_str);
    let (owner, repo) = (
        text("/owner/login").unwrap_or(owner),
        text("/name").unwrap_or(repo),
    );
    let mut out = Ideas::default();
    if !flag(&info, "/has_discussions") {
        return Ok(out);
    }
    out.blocked = blocked(&info, scopes.as_deref(), &api.token()?);
    let data = api.graphql(
        CATEGORIES,
        &json!({ "owner": owner, "repo": repo, "categories": 25 }),
    )?;
    let Some(category) = nodes(&data, "/repository/discussionCategories/nodes")
        .find(|c| {
            c.get("slug")
                .and_then(Value::as_str)
                .is_some_and(|s| CATEGORY_SLUGS.contains(&s))
        })
        .and_then(|c| c.get("id"))
    else {
        return Ok(out);
    };
    let mut cursor = Value::Null;
    for page in 1..=MAX_PAGES {
        let data = api.graphql(
            IDEAS,
            &json!({ "owner": owner, "repo": repo, "category": category, "cursor": cursor }),
        )?;
        let list = data
            .pointer("/repository/discussions")
            .filter(|d| !d.is_null())
            .ok_or_else(|| GhError::Parse("GraphQL sem discussions".into()))?;
        out.open.extend(nodes(list, "/nodes").filter_map(idea));
        if !flag(list, "/pageInfo/hasNextPage") {
            break;
        }
        out.truncated = page == MAX_PAGES;
        cursor = list["pageInfo"]["endCursor"].clone();
    }
    Ok(out)
}

/// O texto e a situação de agora de uma discussion.
pub fn read(api: &GhClient, owner: &str, repo: &str, number: i64) -> Result<IdeaText, GhError> {
    let data = api.graphql(
        IDEA,
        &json!({ "owner": owner, "repo": repo, "number": number }),
    )?;
    let d = data
        .pointer("/repository/discussion")
        .filter(|d| !d.is_null())
        .ok_or_else(|| GhError::Http {
            status: 404,
            message: format!("discussion #{number} não encontrada"),
        })?;
    let text = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or_default();
    Ok(IdeaText {
        node_id: text("id").to_string(),
        title: text("title").to_string(),
        body: text("body").to_string(),
        closed: flag(d, "/closed"),
    })
}

/// Cria a issue, com o rótulo se houver.
pub fn create_issue(
    api: &GhClient,
    owner: &str,
    repo: &str,
    title: &str,
    body: &str,
    label: Option<&str>,
) -> Result<NewIssue, GhError> {
    let labels: Vec<&str> = label.into_iter().collect();
    let v = api.post_json(
        &format!("/repos/{owner}/{repo}/issues"),
        &json!({ "title": title, "body": body, "labels": labels }),
    )?;
    // Sem permissão para rótulos, o GitHub os ignora sem erro.
    let labeled = label.is_none_or(|want| {
        nodes(&v, "/labels").any(|l| {
            l.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.to_lowercase() == want.to_lowercase())
        })
    });
    Ok(NewIssue {
        number: v
            .get("number")
            .and_then(Value::as_i64)
            .ok_or_else(|| GhError::Parse("issue criada sem number".into()))?,
        url: v
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        labeled,
    })
}

pub fn comment(api: &GhClient, node_id: &str, body: &str) -> Result<(), GhError> {
    api.graphql(COMMENT, &json!({ "discussion": node_id, "comment": body }))
        .map(|_| ())
}

pub fn close(api: &GhClient, node_id: &str) -> Result<(), GhError> {
    api.graphql(
        CLOSE,
        &json!({ "discussion": node_id, "reason": "OUTDATED" }),
    )
    .map(|_| ())
}

/// O que impede a decisão, pelo que o GitHub diz do repositório e do token.
/// O token fine-grained e o de GitHub App não informam as permissões: nesses,
/// a falta de escrita só aparece na primeira tentativa.
fn blocked(info: &Value, scopes: Option<&str>, token: &str) -> Option<String> {
    if flag(info, "/archived") {
        return Some("o repositório está arquivado".into());
    }
    if info.get("has_issues") == Some(&Value::Bool(false)) {
        return Some("as issues estão desligadas no repositório".into());
    }
    // `permissions` é o papel da conta; o token de instalação não tem conta.
    if !token.starts_with("ghs_") && !flag(info, "/permissions/push") {
        return Some(
            "a conta do token não tem escrita no repositório (precisa do papel Write)".into(),
        );
    }
    let classic = token.starts_with("ghp_") || token.starts_with("gho_");
    if let (true, Some(scopes)) = (classic, scopes) {
        let has = |s: &str| scopes.split(',').any(|x| x.trim() == s);
        if flag(info, "/private") && !has("repo") {
            return Some("o token não tem o escopo repo".into());
        }
        if !has("repo") && !has("public_repo") {
            return Some("o token não tem o escopo public_repo (ou repo)".into());
        }
    }
    None
}

fn flag(v: &Value, pointer: &str) -> bool {
    v.pointer(pointer).and_then(Value::as_bool) == Some(true)
}

fn nodes<'a>(v: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
    v.pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn idea(d: &Value) -> Option<Idea> {
    let text = |p: &str| d.pointer(p).and_then(Value::as_str);
    let int = |p: &str| d.pointer(p).and_then(Value::as_i64).unwrap_or_default();
    Some(Idea {
        number: d.get("number")?.as_i64()?,
        title: text("/title")?.to_string(),
        url: text("/url")?.to_string(),
        author: text("/author/login").map(String::from),
        excerpt: text("/bodyText")
            .unwrap_or_default()
            .chars()
            .take(EXCERPT_CHARS)
            .collect(),
        votes: int("/upvoteCount"),
        comments: int("/comments/totalCount"),
        created_at: text("/createdAt")
            .and_then(time::parse_rfc3339)
            .unwrap_or_default(),
        reopened: text("/stateReason") == Some("REOPENED"),
    })
}
