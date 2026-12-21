# GitLab como rastreador de issues (épico #460)

Spec do épico #460, escrita sobre o comportamento implementado (#461 a #467). Parte da spec do Jira e GitLab (`2026-10-28-jira-gitlab.md`): o que ela diz sobre o ambiente de sync, o espelho pelo `/sync/push`, a forja GitLab e as conexões do hub continua valendo. Os exemplos são fictícios (`gitlab.example.com`, `acme/acme-web`).

## 1. Escopo

Um projeto com **issues e repositório no mesmo projeto do GitLab** (`gitlab` + `gitlab`), inclusive self-hosted, com espelho das issues, épicos e sub-issues, sessões de issue, de épico e de planejamento, Sala de controle e saúde.

Combinações aceitas (`SUPPORTED_COMBINATIONS`): GitHub + GitHub, Jira + GitLab e GitLab + GitLab. `gitlab` + `github` e `github` + `gitlab` são recusadas pelo cadastro.

Fora de escopo: Epics do GitLab Premium e iterations; transição de status, edição, atribuição e espelho de comentários das issues.

## 2. Modelo e cadastro

`TrackerConfig::Gitlab(GitlabTrackerConfig)`, em `crates/ct-core/src/tracker.rs`:

| Campo | Significado | Padrão |
| --- | --- | --- |
| `path` | caminho do projeto das issues; tem de ser o da forja | o da forja |
| `epic_label` | label que marca o épico; não pode ter papel no `label_map` | `epic` |
| `label_map` | label → `bug`, `chore` ou `ignore` | `bug=bug` |
| `labels` | filtro do sync: só issues com **todas** estas labels | vazio (todas) |
| `milestone` | filtro do sync: título do milestone | vazio (qualquer) |
| `max_issues` | limite do espelho, de 1 a 5000 | 100 |
| `connection` | conexão GitLab do hub, a mesma da forja | a da forja |

- O descritor `GITLAB` passa a ter a capacidade `tracker` além de `forge`.
- A conexão e o caminho são um só para os dois lados (`share_connection`): o que vier num lado vale para o outro, e duas conexões diferentes são recusadas. O caminho diferente entre rastreador e forja também, porque o `Closes #n` só fecha a issue do próprio projeto.
- O work item guarda o `iid`. A referência longa é `acme/acme-web#12`, a curta `#12` e o link `https://gitlab.example.com/acme/acme-web/-/issues/12`.
- O padrão de branch é o do GitHub (`{prefix}/{n}-{slug}`). O `{prefix}` sai do **papel** da label no `label_map`: uma label `bug` fora do mapa não faz `fix/`.
- Banco: `tracker_kind` aceita `gitlab` (migração 58 do `hub.db` e 31 do `ledger.db`).
- Protocolo: hub 1.39 e ambiente 2.37. A UI só oferece as issues no GitLab com hub 1.39 ou maior. Um ambiente anterior ao 2.37 não lê a configuração do hub que traz um projeto desses: atualize-o antes da atribuição.

## 3. Sync

Roda no **ambiente de sync** do projeto, no laço do Jira (`JiraGitlabSync`, intervalo `jira_sync_interval_secs`, e o `sync.now`). A leitura das issues está em `crates/ct-sync/src/gitlab_tracker.rs` e `crates/ct-gitlab/src/issue.rs`. O sync do GitHub do hub pula o projeto.

- **Prontidão:** `glab` instalado, credencial, `glab api version` e o escopo `api` do token (`personal_access_tokens/self`), sem o qual o ciclo falha. O GitLab que não informa os escopos não impede (`api_scope` ausente).
- **Reconciliação** (primeiro ciclo, a cada 24 h ou com a configuração mudada): lista as issues do filtro, abertas e fechadas, as `max_issues` mais recentes por `updated_at`, e poda o que saiu. **Incremental:** `updated_after` = último sucesso menos 5 min.
- A listagem traz a issue inteira. De cada issue nova ou alterada lê-se ainda a hierarquia (GraphQL), 4 em paralelo.
- Mudar o caminho, o host, a `epic_label` ou o `label_map` relê as issues; mudar `labels`, `milestone` ou `max_issues` só poda.
- Poda, falhas e retentativa seguem o Jira: a issue com work item e os ancestrais dela ficam (`gitlab:pinned:`); sem poda com listagem vazia ou que tiraria mais da metade do espelho com o filtro igual; a falha de uma issue vai para `gitlab:retry:`; token recusado, `glab` ausente ou falhas seguidas derrubam o ciclo.
- Cada issue guarda situação, milestone, responsáveis (`username`), labels e o hash da descrição.
- Os MRs, o pipeline e as discussões continuam como na forja GitLab.

## 4. Épicos e sub-issues

O GitLab Free não tem Epics. **Épico** é a issue com a `epic_label`, com ou sem filhos. **Sub-issues** são os itens filhos dela na hierarquia de work items (tasks). Uma issue com filhos tem sub-issues mesmo sem a label. O pai lido no ciclo também corrige os filhos já espelhados que o ciclo não releu. Filho de outro projeto, ou fora do filtro, não entra.

## 5. Sessões

- **Variáveis:** `CTOWER_TRACKER=gitlab`, `GITLAB_HOST`, `CTOWER_ISSUE` (só na sessão de issue) e `CTOWER_ISSUE_REF` (`acme/acme-web#12`, na de issue ou épico). O gestor não as recebe.
- **Instruções:** o system prompt diz como ler e criar issue com o `glab` (com o comando de credencial, nunca o token), que o `Closes #n` vai na descrição do MR e que o MR não é mesclado pela sessão.
- **Guarda-corpo** (`crates/ct-core/src/guard/glab_issue.rs`): bloqueia `glab issue update|close|reopen|delete|subscribe|board` e a escrita em issue pelo `glab api`; pede confirmação para criar issue; libera leitura e nota. `glab mr create` numa sessão de issue exige `Closes #n` (ou `--related-issue n`). O `glab mr merge` é sempre bloqueado. O gestor também não comenta issues nem escreve em MRs.

## 6. Hub

- A primeira atribuição elege o ambiente de sync; só o espelho dele é aceito.
- `hub.tracker.add_issue` aceita `acme/acme-web#12`, `#12`, `12` ou o link (`/-/issues/` ou `/-/work_items/`), com até 3 pais.
- "Ver issue" (`hub.workitem.body`) vem do ambiente de sync; a descrição já é Markdown.
- Saúde: `rastreador_sem_sync`, como no Jira.
- O `issue_view` do gestor é `glab issue view <n> -R acme/acme-web`, com o prefixo da conexão.

## 7. Limitações

- **Release:** só GitHub + GitHub. O hub recusa a configuração e o ambiente recusa a sessão. O épico #460 citava a release no fluxo; ela não foi portada.
- **Modo autônomo, caminhos sensíveis e troca de repositório:** só em projetos GitHub.
- **Execução de épico:** não foi adaptada ao GitLab. O hub não cria nem fecha issues fora do GitHub, e o `glab mr merge` das sessões é bloqueado.
- **Templates de sessão:** não há templates próprios do GitLab. Valem os do GitHub, cujo padrão cita `gh issue view` e `PR`; o system prompt traz os comandos do `glab`. Ajuste o template no projeto (Configurações do projeto › Templates de sessão).
- **"Eu" do rastreador:** o sync guarda os responsáveis, mas não grava o usuário do token, então o que depende de "atribuída a mim" não vale no GitLab.

## 8. Verificação

Testes automáticos com o fake do `glab` (sync, poda, hierarquia, `add_issue`, guarda-corpo, cadastro). O teste manual num projeto fictício de um GitLab self-hosted é o passo previsto no épico #460.
