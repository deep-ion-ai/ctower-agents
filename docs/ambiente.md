# Ambiente (`ctowerd`): configuração, logs, atualização e limpeza

Para quem instala e opera um **ambiente**: a máquina (distro WSL, Linux ou macOS) onde o `ctowerd` roda as sessões dos agentes. O hub, que guarda a configuração dos projetos e a visão consolidada, está em [`hub.md`](hub.md); o ambiente nativo no macOS, em [`ambiente-macos.md`](ambiente-macos.md).

## Instalação e configuração

`ctowerd` roda como serviço systemd de usuário na distro WSL (`scripts/provision/provision.sh`) e escuta só em `127.0.0.1`. O mesmo script instala o hub (`--hub`) ou os dois numa máquina só, já ligados (`--hub --env`); sem opção, instala só o ambiente. Detalhes em [`hub.md`](hub.md). Configuração opcional em `~/.config/ctower/config.toml`:

```toml
port = 7878
claude_bin = "claude"
ctower_bin = "ctower"
worktrees_root = "~/worktrees"
scrollback_bytes = 4194304
pre_trust_worktrees = true          # pré-aceita a confiança do Claude Code nas pastas das sessões

# Prazos das operações git (ct-git). Lidos ao subir o ctowerd: depois de
# editar, reinicie o serviço. Passou do prazo, o git é morto e a operação
# falha com erro de prazo (nada fica pendurado no daemon).
git_local_timeout_secs = 30         # status, diff, merge, worktree, config (padrão 30; 0 vira 1)
git_network_timeout_secs = 120      # fetch, push e clone: remoto que não responde (padrão 120)

# Sincronização com o GitHub (somente leitura). Token: o da conexão GitHub
# do projeto no hub, ou da `github` padrão (a fonte `cli` é o `gh auth token`
# do gh_bin), com a sobrescrita [connections."nome"] deste ambiente abaixo
gh_sync_interval_secs = 180         # 0 desliga o laço; `sync.now` da UI continua funcionando
gh_api_url = "https://api.github.com"
gh_bin = "gh"

# Projetos Jira (issues lidas pelo jira-cli do ambiente; veja abaixo)
jira_sync_interval_secs = 300       # 0 desliga o laço; `sync.now` da UI continua funcionando
jira_bin = "jira"                   # nome no PATH ou caminho absoluto (/opt/homebrew/bin/jira)
jira_list_timeout_secs = 120        # prazo de cada página do `jira issue list` (a que falha é pedida de novo até 2 vezes)
jira_view_timeout_secs = 30         # prazo do `jira issue view` e das outras chamadas ao jira-cli
glab_bin = "glab"                   # GitLab dos projetos Jira e GitLab (issues, MRs, branch remota); /opt/homebrew/bin/glab

# Atualização do ctowerd/ctower (build local; veja "Atualizar" abaixo)
update_repo = "https://github.com/deep-ion-ai/ctower-agents.git"
update_ref = "release"              # canal: a última release publicada (padrão), uma branch (ex.: "develop") ou uma tag
update_check_interval_hours = 6     # 0 desliga a verificação periódica

# Hub (cthubd): origem dos projetos atribuídos a este ambiente (docs/hub.md).
# Obrigatório para executar: sem hub_url e hub.token o ambiente não tem projetos
# nem inicia sessões (retomada, hooks e MCP continuam).
hub_url = "http://hub.example.com:7879"
config_pull_interval_secs = 60      # pull da configuração; 0 desliga o laço
repos_root = "~/projetos"           # clone das atribuições sem repo_path
retention_days = 30                 # poda dos work items inativos já no hub; 0 desliga
secrets_max_age_hours = 24          # aviso de secrets de configuração velha no spawn; 0 desliga
test_mode = false                   # ambiente de teste: a UI o marca (docker/test, #176)

# Limpeza após a conclusão do work item (veja "Limpeza do ambiente" abaixo).
# Tabela no fim do arquivo: as chaves acima ficam fora dela.
[cleanup]
check_interval_hours = 6            # job que monta o plano (também no boot); 0 desliga
auto = false                        # true: executa as etapas pendentes depois de cada verificação
min_age_hours = 24                  # horas desde a conclusão antes de limpar
min_idle_hours = 24                 # horas desde o último evento de sessão do work item
end_idle_sessions_hours = 0         # encerra a sessão ociosa de issue concluída após N h; 0 = só à mão
remove_agent_transcripts = true     # apaga os transcripts do Claude Code do worktree que saiu (com backup)
target_idle_days = 14               # apaga só o target/ de worktree que fica, inativo há N dias; 0 desliga

# Recursos da máquina (veja "Recursos da máquina" abaixo).
[resources]
usage_interval_minutes = 10         # medição do disco ocupado pelo Control Tower (também no boot); 0 desliga
report_interval_minutes = 5         # retrato dos recursos enviado ao hub (máquina e uso do disco); 0 desliga

# Log em arquivo, que a tela Logs da UI lê (veja "Logs" abaixo).
[logs]
dir = ""                            # vazio = ~/.local/state/ctower/logs (~/Library/Logs/ctower no macOS)
max_file_mb = 10                    # tamanho de cada arquivo antes de rotacionar; 0 desliga o arquivo
max_files = 5                       # arquivos guardados, contando o atual (ctowerd.jsonl, .1 … .4)
retention_days = 7                  # dias do log diário (ctowerd.AAAA-MM-DD.log); 0 desliga o arquivo diário

# Comando de credencial de uma conexão do hub só deste ambiente, no lugar da
# fonte dela no hub (veja "Credencial por ambiente" abaixo). Uma tabela por
# conexão, pelo nome dela no hub.
[connections."jira-acme"]
credential_cmd = "/usr/bin/pass show acme/jira | head -1"  # vazio ou ausente = a fonte do hub
[connections."github"]
credential_cmd = "gh auth token"
```

`update_ref` e `gh_sync_interval_secs` também podem ser editados pela UI (`env.config.set`): o daemon grava no `config.toml`, preservando o resto do arquivo, e aplica sem restart. O mesmo vale para `[connections]`, em Configurações › Ambiente › Credenciais das conexões (`env.connections.get|set`, só no app desktop).

### Permissões pela UI

Cada sessão instala também o hook `PostToolUse` (matcher `Bash`, #399, ambiente 2.34): o `gh pr merge` que terminou bem (não interrompido) vira o evento `pr_merge_seen` no work item da sessão, sem o comando, e o daemon envia o outbox ao hub na hora, sem esperar o envio periódico de 5 s; o hub relê os PRs do projeto e o motor da execução de épico percebe o merge em segundos. Os outros comandos saem do hook sem falar com o daemon.

Cada sessão instala o hook `PermissionRequest` do Claude Code. Quando uma UI acompanha os pedidos (`session.permission.watch`), o pedido aparece nela (push `permission_request`) e o agente espera até 2 min pela resposta (`session.permission.respond`: permitir, sempre nesta sessão, negar ou responder no terminal). Sem resposta nesse prazo, sem UI acompanhando ou com o daemon fora do ar, o Claude Code mostra o menu de sempre no terminal.

### Sincronização com o GitHub

A cada ciclo o daemon espelha as issues abertas e as fechadas nos últimos 30 dias, as sub-issues dos épicos abertos e os PRs das branches dos work items, usando ETag. A branch serve só para descobrir um PR novo: todo PR que o espelho tem como aberto é relido pelo número (`GET /repos/{o}/{r}/pulls/{n}`, com ETag próprio), seja qual for a branch ou o status do work item (sem branch, concluído, aguardando o épico, PR de outra branch ou de branch apagada, #349). O PR que a descoberta já trouxe na rodada não é lido de novo, e o que responde `404` ou `410` fecha no espelho, sem mudar o work item. PR aberto leva o work item a `em_revisao`; PR mesclado, a `concluido`. Falhas mantêm o cache e aplicam backoff de até 15 min.

Para cada PR aberto do espelho (e o da branch de integração do modo autônomo para a base), o ciclo também lê os checks do head (`head_sha`, #129): `GET /repos/{o}/{r}/commits/{sha}/check-runs` e `GET .../commits/{sha}/status`, cada um com o ETag da leitura anterior do mesmo SHA (o `304` não gasta cota). Um SHA igual ao do ciclo anterior com todos os checks concluídos não é relido; SHA novo é lido inteiro, sem ETag. O espelho (`pr_checks`, no `ledger.db` e no `hub.db`) guarda por PR a situação geral (`pending`, `success` ou `failure`: um check falho vence os que ainda rodam; sem checks, `pending`) e, por check, o nome (`name` do check run ou `context` do status), a conclusão (`null` = em andamento), a URL e o `job_id` do Actions (do `details_url` `.../job/<id>`, do `external_id` numérico ou, no app `github-actions`, do `id` do check run). PR que fecha, é mesclado ou deixa de ser observado sai do espelho dos checks. Um erro HTTP nos checks de um PR (ex.: token sem permissão de checks) não derruba a rodada: os checks dele ficam como estavam. Na árvore do projeto, o `summary.pr_checks` do work item traz o resumo do PR aberto (`{ state, total, failed, pending, text }`, ex.: "3 checks, 1 falhou"; ambiente 2.21 e hub 1.21). Para quem consome: `Ledger::pr_checks(project_id, number)`, `Ledger::pr_checks_for_work_item(work_item_id)` e `Ledger::list_pr_checks(project_id)` (os mesmos no `Hub`, mais `Hub::pr_checks_by_head(project_id, head, base)`), e `GhClient::job_log_tail(owner, repo, job_id, max_bytes)` para o trecho final do log de um job do Actions (segue o redirecionamento sem o token; `None` = log expirado ou sem acesso). A primeira versão com checks relê, uma vez e sem ETag, as issues e o PR da branch de integração (`MIRROR_VERSION` 3).

### Ferramentas MCP do agente

As sessões falam com o ledger pelo servidor MCP `ctower` do ambiente (`/mcp`, a sessão vem do cabeçalho `X-Ctower-Session`). Ferramentas da sessão de issue, épico ou projeto:

- `ledger_record_decision`, `ledger_list_decisions`, `ledger_set_status` e `ledger_get_context`: decisões, status e contexto do work item.
- `rules_get` e `rules_propose`: regras do agente do projeto e do épico.
- `issue_propose_model`: sugere o modelo e o esforço de uma issue (proposta pendente no hub).
- `share_file`: compartilha um `.md` com o usuário.
- `ledger_start_sub_issue`: só na sessão de um épico.
- `autopilot_set_dependencies { items: [{ number, blocked_by: [{ number, reason }] }], order? }` (#215, ambiente 2.24): só na sessão de análise de dependências do piloto automático (a sessão do projeto iniciada pelo hub com `session.start_project { …, analysis: true }`, marcada com o evento `autopilot_analysis`). Repassa ao hub (`POST /agent/v1/autopilot/dependencies`, token de agente) as dependências entre as issues da fila e a ordem sugerida; veja "Análise de dependências" em docs/hub.md.
- `epic_set_plan { nodes: [{ number, model, effort?, areas, reason?, blocked_by: [{ number, reason }] }], summary?, proposals?: [{ kind, title, body?, from?, keep_original?, model, effort?, areas, blocked_by: [{ number? | proposal?, reason }], blocks?, position, reason }] }` (#299, ambiente 2.25; propostas com os campos de um nó desde o #444): só na sessão de plano da execução de épico (a sessão do projeto iniciada pelo hub com `session.start_project { …, epic_plan: <épico> }`, marcada com o evento `epic_plan`). Repassa ao hub (`POST /agent/v1/epic/plan`, token de agente) o plano do épico. Depois de gravar, a sessão não encerra: fica à disposição do desenvolvedor até a aprovação, e cada nova gravação vira uma versão nova (#442); veja "Execução de épico" em docs/hub.md. Sem token de agente, e sem o hub entregar um na hora, o `session.start_project` com `epic_plan` é recusado com `AGENT_TOKEN_MISSING` (-32054, #341, ambiente 2.29).

As ferramentas que vão ao hub usam o token de agente (`hub-agent.token`), que o hub entrega sozinho no `GET /sync/config` (#341): sem o arquivo, o ambiente o pede, e um `401` faz o ambiente pedir outro e repetir a chamada uma vez. Veja "Token de agente" em docs/hub.md.
- `epic_report_blocker { reason, suggestion? }` (#300, ambiente 2.28): só na sessão de sub-issue da execução de épico (work item com o evento `epic_run_session`). Repassa ao hub (`POST /agent/v1/epic/blocker`) o aviso de que o plano está errado para a sub-issue; ela fica bloqueada até o desenvolvedor decidir.
- `pr_feedback` (#133): checks e review do PR do work item da sessão (o aberto mais recente ou, sem aberto, o último), lidos **só do espelho**, sem chamar o GitHub (no projeto GitLab, os do pipeline e das discussões do MR, #134). Devolve `pr` (com `head_sha`), `mirror.synced_at` e `mirror.age_secs` (a última rodada bem-sucedida do sync: compare o `head_sha` com o seu último push), `checks` (situação, resumo, `stale` quando os checks são de outro head e, por check, `name`, `source`, `state`, `conclusion`, `url` e `job_id`), `review` (threads não resolvidas com arquivo, linha, autor, `author_association`, `external` e URL; reviews com changes requested) e `text`. O texto dos comentários e dos logs só aparece em `text`, entre `<<<DADOS>>>` e `<<<FIM DOS DADOS>>>`, depois do aviso fixo de que é dado e não instrução; um `<<<` dentro do conteúdo é desfeito, para não fechar o bloco. Comentário de autor externo (que não é `OWNER`, `MEMBER` nem `COLLABORATOR`) vem marcado e **sem o texto**, só com os metadados. Sem PR, a resposta é normal: `has_pr: false` e a mensagem "sem PR".
- `pr_check_log { check | job_id, max_bytes? }` (#133): trecho final do log de um check do PR aberto da sessão, baixado na hora no GitHub Actions com o token do GitHub do ambiente (`GhClient::job_log_tail`) ou, no MR do GitLab (#134), pelo `glab api .../jobs/<id>/trace` com a credencial da conexão do GitLab do projeto. Só aceita um check que está no espelho para aquele PR, pelo nome ou pelo `job_id` (nome repetido: o falho; ainda ambíguo, pede o `job_id`). Padrão de 24 KiB, no máximo 32 KiB. Check sem `job_id` (commit status externo) responde que não há log, com a URL do check.

As instruções do servidor MCP e o system prompt da sessão autônoma pedem ao agente que consulte `pr_feedback` antes de dizer que o PR está pronto. O texto de `pr_feedback` sai de `ct_ledger::pr_feedback_text`, função pura que o "Enviar ao agente" (#132) e o piloto automático do hub (#184) também usam.

### Projetos Jira

O laço do GitHub pula os projetos com rastreador Jira: as issues deles vêm do [jira-cli](https://github.com/ankitpokhrel/jira-cli) do ambiente, sem rede própria do daemon. O daemon resolve a credencial pela fonte da conexão do Jira do projeto, com a sobrescrita deste ambiente (comando, secret do hub ou arquivo; o comando roda com `/bin/sh -c`, sem TTY, prazo de 10 s, só a primeira linha) e passa o token como `JIRA_API_TOKEN` só ao processo do `jira`; a senha não vai para log, evento nem mensagem de erro. A senha fica em cache na memória do daemon, e a fonte só é lida de novo quando o cache está vazio (primeiro ciclo, fonte alterada), quando o Jira recusa a senha (401) e no "Buscar issues agora" (`sync.now`). Nos ciclos do laço, a prontidão marca a credencial vinda do cache (`credential_cached`), porque o comando não rodou na checagem. Um 403 numa issue só falha a issue, sem trocar a senha. A configuração do jira-cli é a do ambiente (`~/.config/.jira/.config.yml`, gerada por `jira init`, ou o `config_file` da conexão do Jira como `JIRA_CONFIG_FILE`), com o `server` igual à URL da conexão. URL, `config_file`, host do GitLab e credencial vêm das conexões que o pull traz (#277): o cadastro do projeto só as referencia, e o projeto sem conexão (ou com ela fora do pull) fica com o sync em erro, pedindo a conexão em Hub › Projetos. O ciclo lista as issues alteradas desde o último sucesso (`updated >= -<m>m`), relê com `jira issue view --raw` só as novas ou alteradas e reconcilia uma vez por dia (abertas e fechadas nos últimos 30 dias). Categoria de status `done` fecha a issue. Com o cache do `gpg-agent` expirado, o comando de credencial falha ou trava; quando ele precisa rodar, o sync fica em erro com o motivo e o backoff vale como no GitHub; rode o comando num terminal do ambiente e o ciclo seguinte volta. O `env.info` mostra a prontidão (`trackers`): jira-cli e versão, configuração, servidor, credencial, `jira me` e versão do Jira. Só o ambiente de sync do projeto envia o espelho ao hub.

### Responsáveis e o "eu" do rastreador

Cada issue do espelho guarda os identificadores dos responsáveis (`assignees`): no GitHub, o `login` de cada um; no Jira, os do `fields.assignee` que vierem (`name` e `key` no Server/DC, `accountId` e `emailAddress` no Cloud). O "eu" do projeto fica no `sync_state` (`me`): no GitHub, o login do token que o sync usa (o do daemon ou, no hub, o do hub); no Jira, a saída do `jira me` do ambiente de sync, que também vai na prontidão (`jira.me`) e chega ao hub pelo `tracker_status`. O `jira me` não fala com o servidor: imprime o `login` do `.config.yml` gravado pelo `jira init`, que é o username no Server/DC e o e-mail no Cloud. A comparação não diferencia maiúsculas e aceita qualquer um dos identificadores; no Cloud, ela depende de o Jira mandar o `emailAddress` do responsável (a privacidade da conta pode escondê-lo).

### Credencial por ambiente

A credencial de cada conexão (Jira, GitLab, GitHub) vem da fonte cadastrada no hub (comando, secret do hub, arquivo ou, no GitHub, o `gh auth token`) e é a mesma para todos os ambientes. Quando o caminho do binário, o gerenciador de senhas ou o arquivo muda de um ambiente para outro (por exemplo, `/opt/homebrew/bin/pass` no macOS e `/usr/bin/pass` no Linux), cada ambiente pode usar o seu próprio comando em `[connections."nome"] credential_cmd`, pelo nome da conexão no hub. Pela UI, em Configurações › Ambiente › Credenciais das conexões (app desktop, `env.connections.get|set`): a tela lista as conexões que o ambiente conhece, com a fonte do hub (o tipo e, no secret e no arquivo, o nome e o caminho; nunca o token nem o comando do hub), os projetos daqui que usam cada uma e o comando deste ambiente. A sobrescrita cujo nome não existe mais no hub aparece para ser apagada. O comando deste ambiente vale no sync, no "Ver issue", no glab, no `ct-gh` e no prompt da sessão: os prefixos `{{jira}}` e `{{glab}}` que a UI recebe do ambiente já o trazem, e o prompt montado com o comando da conexão do hub tem o `"$(<comando>)"` trocado pelo daqui. A gravação edita o `config.toml` no lugar e vale no próximo uso, sem reiniciar (o token em cache dos projetos da conexão é descartado). Os outros ambientes e o hub continuam iguais, e o comando nunca é enviado ao hub.

O antigo `[credentials."owner/repo"]` (`tracker_cmd`, `forge_cmd`, #143) não tem mais tela: o pull o converte em `[connections]`, e o que não converte (projeto sem conexão aqui, ou comando em conflito com outro da mesma conexão) continua valendo por projeto, com aviso no log. Na prontidão (`env.info.trackers`), `credential_from_env` indica que a credencial veio desse `[credentials]`.

**Token do GitHub.** Vem da conexão GitHub do projeto (ou da `github` padrão), com a sobrescrita acima; a tela própria do token do ambiente saiu (#276). O `~/.config/ctower/github.token` que ela gravava é migrado no boot e no pull: cada conexão GitHub em uso aqui, sem sobrescrita, ganha `credential_cmd` que lê o token, e o arquivo vai para `~/.config/ctower/github-env.token` (o comando lê esse caminho; apagar a sobrescrita não a faz voltar). Se a conexão do hub usa `file` com um caminho que não existe nesta máquina (o `github.token` do hub, por exemplo) e não há sobrescrita, o sync do GitHub falha com um erro que pede a sobrescrita da conexão neste ambiente (ex.: `gh auth token`); o ambiente não cai sozinho no `gh` local, que pode ser outra conta. A tela marca essa conexão.

### Épico da sessão de issue

As regras do épico chegam à sessão de uma issue pelo espelho do rastreador (`issue_cache`), que liga a issue ao épico. Num projeto Jira, se a issue ainda não está no espelho (sync falhando, issue fora do JQL), o `session.start` lê a issue direto no Jira com `jira issue view` e a grava no cache antes de criar a sessão. Se mesmo assim não der para resolver o épico, a sessão sobe com um aviso no system prompt para o agente parar e perguntar antes de trabalhar. Também saem o alerta `epic_unresolved` na UI e um evento no work item, e `ledger_get_context` e `rules_get` trazem `epic_resolution: "falhou: <motivo>"`, com o último erro do sync quando ele está falhando. Com o épico resolvido, `epic_resolution` vem como `"ok"`.

Para trabalhar numa issue do Jira fora do JQL, `tracker.add_issue { project_id | owner+repo, key }` a traz ao espelho deste ambiente pelo ID (`ACME-123`, `123` ou o link da issue), com os pais dela (o épico, pelo Epic Link ou pelo `parent`). Pelo hub, `hub.tracker.add_issue` chama o mesmo método no ambiente de sync do projeto. Já no espelho, a resposta vem sem chamar o Jira. No ambiente de sync, as issues gravadas sobem ao hub como `issue_mirror` e o outbox é enviado antes da resposta. Sem work item, a issue sai na próxima reconciliação com poda; com work item, fica (`jira:pinned`). Cada erro tem a sua mensagem: chave inválida ou de outro projeto, issue que não existe no Jira, tipo ignorado pelo mapa de tipos, e credencial que falhou ou senha recusada.

### Rótulo de aprovação

Com o rótulo de aprovação exigido no cadastro do projeto no hub (`approval: { label, required: true }`, #124, veja o [hub](hub.md)), o `session.start` de uma issue sem o rótulo é recusado pelo ambiente antes de criar work item, branch ou worktree, com o erro `APPROVAL_REQUIRED` (-32052) e a mensagem `aguardando aprovação: <item> não tem o rótulo "<rótulo>", que o projeto exige para iniciar sessão`. Os rótulos são os do espelho (`issue_cache.labels`, do GitHub ou do Jira); com a issue fora do espelho, valem os `labels` do pedido. O épico conta pelo próprio rótulo e a sub-issue pelo dela; `ledger_start_sub_issue` também recusa a sub-issue sem o rótulo. `override_approval: true` ("Iniciar mesmo assim", que só a UI manda depois da confirmação) inicia mesmo assim e grava a decisão `orientada` "Sessão iniciada sem o rótulo de aprovação" no work item, ligada à sessão. A sessão autônoma (`autonomous: true`, #181) passa pela mesma regra, antes de alinhar a branch de integração. `session.start_project` (planejamento) e `session.start_gestor` não passam pela regra. Projeto local legado e hub anterior: o padrão, sem exigir.

### Sessão de release

`session.start_release { project_id | owner+repo, prompt, model?, effort?, mode?, remote_control?, cols?, rows? }` (#204, ambiente 2.23; também pelo canal do hub) inicia a sessão de release do projeto: no clone principal (`repo_path`), sem branch nem worktree, no work item sentinela `#-1` do projeto. Recusa projeto que não é GitHub + GitHub, com a release desligada no hub (`Project.release`), sem o secret de `release.token_secret` no cache de secrets e com outra sessão de release viva no projeto (`RELEASE_BUSY`, -32053; a conferência e a criação da sessão são atômicas). O processo recebe `CTOWER_SESSION_KIND=release` (o perfil `release` do guarda-corpo no `ctower hook`), o secret do token também como `GH_TOKEN` e, no system prompt, os limites da sessão. As outras sessões do projeto não recebem esse secret (veja "Secrets nas sessões" no [hub](hub.md)).

O `ctower release <etapa>` (só dentro da sessão de release) fala com o daemon pelo token da sessão (`CTOWER_SESSION_TOKEN`), como o `ctower secret get`:

- `POST /session/release/context` devolve `{ session_id, owner, repo, release, api_url }` (a configuração normalizada e a raiz da API do GitHub do ambiente); `403` numa sessão que não é de release, `401` sem token válido.
- `POST /session/release/event` grava o desfecho da etapa (`{ step, result, message, pr?, sha?, details? }`, até 64 KiB) como evento `release_step` no work item da sessão; responde `{ id }`. Mesmos `401`/`403`, e `400` sem `step` ou `result`.
- O token vem do `/session/secret` com o nome de `token_secret`. As chamadas ao GitHub saem do próprio `ctower`, com esse token (nunca o `gh auth` do ambiente). As esperas consultam a cada 15 s.

### GitLab

O repositório dos projetos Jira e GitLab fica no GitLab (self-hosted, HTTPS ou SSH). No projeto GitLab + GitLab, as issues também: o laço do GitHub o pula, e o mesmo ciclo do Jira lê as issues e a hierarquia de work items pelo glab (veja "Projetos" em [`hub.md`](hub.md)). O clone é um `git clone` da URL do cadastro, sem pedir senha (`GIT_TERMINAL_PROMPT=0`). Por HTTPS, ele leva o token da conexão do GitLab do projeto, resolvido como no sync (com a sobrescrita deste ambiente): o git recebe o cabeçalho `Authorization` só para o host da URL e só naquele processo (`GIT_CONFIG_COUNT`), sem o token no `argv`, na URL do `origin` ou no `.git/config` (#281). Sem token, ou por SSH, vale a credencial do git do ambiente (credential helper, como o `osxkeychain`, ou a chave SSH). Se o clone falhar, o relato da atribuição sai com erro, com o que conferir e o comando para clonar à mão. O `git fetch` e o `git push` que as sessões rodam no clone usam o mesmo token (#334): a sessão do projeto GitLab com clone por HTTPS recebe um credential helper do git, `ctower git-credential`, registrado só para o host da URL de clone por variáveis `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` do processo (sem `argv`, sem URL do `origin` e sem `.git/config`). Quando o git pede a credencial, o helper pergunta ao `ctowerd` (`POST /session/git-credential`, com o token da sessão), que resolve o token da conexão pelo resolvedor do ambiente, o mesmo do clone e do sync (com a sobrescrita deste ambiente), e responde `username=oauth2` e `password=<token>` só se o protocolo for `https` e o host (com a porta) for o do clone; para outro host, SSH ou erro, o helper não imprime nada e o git segue. O token entra no mascaramento da sessão (`***CONEXAO_TOKEN***`) e a falha em resolvê-lo aparece no stderr do git, sem o valor. **Ordem**: o helper do Control Tower é o último da lista, depois dos de `~/.gitconfig` e do sistema (como o `osxkeychain` ou o `~/.git-credentials`): quando o ambiente tem uma credencial para o host, ela continua valendo e o helper nem roda; sem ela, o `fetch` e o `push` usam o token da conexão. Um clone existente vale se o `origin` for o mesmo host e caminho, em HTTPS ou SSH. No mesmo ciclo do Jira, o daemon resolve o token pela fonte da conexão do GitLab do projeto (como no Jira, com a sobrescrita deste ambiente) e chama o [glab](https://gitlab.com/gitlab-org/cli) com `GITLAB_HOST` da conexão e `GITLAB_TOKEN` só no ambiente do processo, sem ler nem alterar a configuração global do glab: `glab version` e `glab api version` na prontidão (`env.info.trackers[].gitlab`) e `glab mr list -R <caminho> --all -s <branch> -F json` para cada work item em andamento. MR aberto leva a `em_revisao` e mesclado a `concluido`, como o PR. Dos MRs abertos, o mesmo ciclo lê também o pipeline e as discussões (#134), no formato dos checks e das threads do GitHub, para a revisão do item, o "Enviar ao agente" e o `pr_feedback` funcionarem igual: `glab api projects/<p>/merge_requests/<iid>/pipelines` (o pipeline mais novo do `sha` do MR; sem nenhum, o de merged results ou merge train, `refs/merge-requests/<iid>/merge` ou `/train`, se for mais novo que os do branch) e `pipelines/<id>/jobs` viram os checks do head (`pr_checks`; cada job é um check com o `job_id` do GitLab; `failed` com `allow_failure` passa como `neutral`, `manual` que bloqueia o pipeline conta como falha `action_required`, `canceled` como `cancelled`), relidos enquanto o SHA for novo, houver job em andamento ou algum tiver falhado (um job reexecutado no mesmo commit), e só regravados e mandados ao hub quando mudam; `merge_requests/<iid>/discussions` (as resolvíveis com nota não resolvida) e `merge_requests/<iid>/reviewers` (estado `requested_changes`) viram as threads e os pedidos de mudança (`pr_review_item`), relidos quando o `updated_at` do MR muda. A thread leva arquivo e linha da `position` (vazio na discussão geral do MR), nunca fica `outdated` (o `head_sha` da `position` muda a cada push, mesmo sem mexer nas linhas comentadas) e aponta para `#note_<id>`. Como o GitLab não tem `authorAssociation`, o nível do autor no projeto (`members/all/<id>`, com os herdados do grupo, consultado uma vez por autor no ciclo) vira `OWNER` (50 ou mais), `MEMBER` (40), `COLLABORATOR` (30) ou `NONE`: abaixo de developer, ou fora do projeto, o comentário é externo. A falha na leitura de um MR não derruba o ciclo (fica o que estava gravado). No ambiente de sync, o `pr_mirror` do MR leva ao hub a fotografia dos checks e do review e sobe de novo quando eles mudam. O log de um job é lido só sob demanda, pelo `jobs/<id>/trace` (o fim do log, a partir do começo de uma linha): no MCP (`pr_check_log`) e no "Ver log" do hub, que o pede ao ambiente de sync pelo canal (`tracker.check_log`, ambiente 2.31 e hub 1.31). Pipelines filhos (jobs `trigger`) ficam de fora. A limpeza apaga a branch remota no GitLab (`glab api -X DELETE`) só se a ponta for o último commit do MR. O guarda-corpo bloqueia sempre o `glab mr merge` e o merge pelo `glab api`.

### Envio ao agente (checks e review do PR)

"Enviar ao agente" (#132, ambiente 2.30) leva à sessão do work item o pedido que a pessoa montou e revisou na UI, com os checks falhos e as threads de review marcadas (veja "Checks e review" em docs/hub.md). Três caminhos, todos também pelo canal do hub:

- **Sessão viva:** `session.feedback { session_id, text, sent }` cola o texto no PTY (bracketed paste, `ESC[200~` … `ESC[201~`) e dá Enter. O texto passa pela mesma limpeza do `session.continue` (sem caracteres de controle; `\r` vira quebra de linha), não pode ser vazio e tem até 32 KiB. Sessão que não está viva neste daemon é recusada. Diferente do teclado da UI, não grava `human_input`.
- **Retomar:** `session.resume { session_id, prompt, feedback }`, com o pedido no `prompt` (obrigatório junto com `feedback`).
- **Sessão nova:** `session.start { …, prompt, feedback }`, com o pedido no fim do prompt do template (a modal de início abre com ele). Não vai junto com `autonomous` nem com `epic_run`.

`sent` e `feedback` são o resumo do que foi (`FeedbackSent`): `prs`, `checks` (`{ pr, name, log }`, `log` = levou trecho do log), `threads` (`{ id, pr, path, line, author, external }`) e `edited` (a pessoa mudou o texto montado). Precisa de ao menos um check ou uma thread. Cada envio grava no work item o evento `pr_feedback_sent` com `via` (`input`, `resume` ou `start`), um `summary` para a linha do tempo ("PR #12 · 1 check · 2 threads (1 externa)"), `edited`, `text_bytes` e o resumo; o texto (com o log e os comentários) nunca vai ao ledger. No resume e no start, a sessão já subiu quando o evento é gravado: uma falha ao gravar só vai ao log.

### Modo autônomo (branch `wip/autonoma`)

Quando o hub liga o modo autônomo de um projeto neste ambiente (`Project.autonomy_runner`, #181; veja "Modo autônomo e a branch `wip/autonoma`" em docs/hub.md), o ambiente cuida da branch de integração no clone do projeto, sem mexer na árvore de trabalho dele:

- **Ao aplicar a configuração:** cria a branch (padrão `wip/autonoma`) no `origin` a partir da base, se faltar, e abre o PR rascunho `branch → base` pela API do GitHub, com o token do ambiente. Sem integração com o GitHub, a branch sai e o relato avisa para abrir o PR à mão.
- **Sub-issue da execução de épico** (#298, ambiente 2.26): `session.start { …, epic_run: { base } }`, que só o motor do hub manda, inicia a worktree da sub-issue a partir da branch dada (a `wip` do épico, que precisa existir no `origin` e é buscada de lá antes, para a sub-issue já ter os bloqueantes mesclados, #341) e marca o work item com o evento `epic_run_session`. A sessão aceita texto no `session.continue` (correção do CI, pedido de merge e de rebase). Não vai junto com `autonomous`. `worktree.remove { owner, repo, gh_number }` (também pelo canal do hub) remove o worktree dessa sub-issue com a etapa "worktree" da limpeza, mesmo sem estar concluída e sem esperar `min_idle_hours`, e com as mesmas proteções. Devolve `{ removed, worktree, reason }`; outro work item é recusado. O teclado da UI nessa sessão (`session.input` ou o canal de entrada do `/ws`) grava o evento `human_input` (#301, ambiente 2.27), no máximo um por minuto por sessão; o hub usa o evento para marcar a sub-issue como assumida. O `session.continue` não grava.
- **Branch de integração do épico** (#341, ambiente 2.29): `epic_run.prepare { owner, repo, epic, title }` (também pelo canal do hub; o motor da execução de épico o manda antes da sessão de plano) usa a branch registrada no work item do épico ou calcula o nome pelo padrão do projeto. Se ela já está no `origin`, nada muda; se existe só no clone, sobe a local; senão, cria a partir de `origin/<base>`. Registra a branch no work item do épico, sem worktree, e devolve `{ branch, published }` (`existing`, `local` ou `base`). Desde o 2.33 (#396), aceita `integrated` (o PR `wip → base` do épico já foi mesclado) e deixa a branch em dia com a base: a que está no `origin` recebe a base (fast-forward quando está toda nela, senão merge, sem force); a ausente nasce de `origin/<base>` (`recreated` quando estava registrada); a do clone só sobe com trabalho fora da base e sem `integrated`. A resposta traz também `aligned` (`up_to_date`, `updated` ou `conflict`) e `conflict_files`; no conflito, nada é enviado.
- **Sessão autônoma** (`session.start` com `autonomous: true`, ou "Sessão autônoma" na modal de início): antes de criar a worktree, o ambiente traz a base para a branch, num worktree temporário: `merge` (commit de merge, push sem força) ou `rebase` (push com `--force-with-lease`), conforme o projeto. Sem conflito, a worktree da issue sai da branch de integração, e o system prompt instrui o agente a abrir o PR (MR no GitLab) contra ela, com o comando da forja (`gh pr create --base wip/autonoma` ou `glab mr create -R <caminho> -b wip/autonoma`). A instrução vale também na retomada e nas sessões seguintes da mesma issue (evento `autonomy_session` no work item).
- **Prompt da sessão autônoma** (#191, ambiente 2.19): no `session.start` com `autonomous: true`, o `prompt` é opcional. Sem ele (ou vazio), o ambiente monta o prompt depois de decidir a branch e a worktree, com o template autônomo do projeto (`session_templates.autonomous`, vindo do hub) ou, vazio ou só com espaços, o padrão do `ct-core` (`DEFAULT_AUTONOMOUS_TEMPLATE`): trabalhar sem perguntar, registrar as decisões com origin `autonoma` e abrir o PR (ou MR) da branch da sessão para a de integração. Variáveis: `{{kind}}`, `{{number}}`, `{{ref}}` (`acme/acme-web#12` ou `ACME-123`), `{{owner}}`, `{{repo}}`, `{{title}}`, `{{branch}}`, `{{integration_branch}}`, `{{protected}}`, `{{change}}` (`PR` ou `MR`) e `{{closes}}` (a linha que liga a issue no corpo do PR: `Closes #12` no GitHub, a forma que o guarda-corpo exige no `gh pr create`, ou a chave `ACME-123` no Jira; o padrão pede essa linha); variável desconhecida fica como está, como na UI. Com `prompt`, vale o texto enviado. Sem `autonomous`, o `prompt` continua obrigatório. Um ambiente anterior à 2.19 recusa o `session.start` autônomo sem `prompt` (`-32602`).
- **Conflito:** nada é enviado ao `origin`, a sessão não começa (erro `-32050`, `AUTONOMY_CONFLICT`), o relato `conflict` sobe ao hub com os arquivos em conflito e sai o alerta `autonomy_conflict` (com um evento no work item do projeto). Resolva numa sessão do projeto, trazendo a base para a branch; o próximo alinhamento volta o relato para `ok`.
- **Alinhar sem iniciar:** `autonomy.align { project_id | owner+repo }` (também pelo canal do hub) faz só o alinhamento e devolve o relato.
- **Continuar depois do limite do plano** (#183, ambiente 2.20): `session.continue { session_id }` (também pelo canal do hub) escreve no PTY da sessão viva o texto fixo "O limite do plano renovou. Continue a issue de onde parou, sem perguntar." e Enter, e grava o evento `session_continued` no work item. É o que o agendador do piloto automático usa para retomar a sessão estacionada depois do reset; nunca leva texto livre. Sessão que não está viva neste daemon é recusada. Ambiente anterior à 2.20 responde `-32601` e o hub registra `resume_failed`. Desde a 2.22 (#184), `session.continue { session_id, text }` escreve `text` no lugar do texto fixo: é o pedido de correção ou de merge do fechamento autônomo do hub. Só vale numa sessão autônoma (o work item tem o evento `autonomy_session`; senão, `-32602`), com até 16 KB depois da limpeza: `\r` vira quebra de linha e os outros caracteres de controle (o ESC das sequências do terminal, inclusive) saem, então o texto não manda teclas ao terminal. O texto não vai ao ledger: o `session_continued` leva só `text_bytes`. A sessão autônoma também recebe `CTOWER_AUTONOMY_BRANCH` (a branch de integração), e o `ctower hook` só deixa `gh pr merge` em PR com essa base. Desde a 2.24 (#215), a sessão de análise de dependências do piloto (evento `autopilot_analysis` com o id dela) também aceita `text`: é o pedido de reanálise das issues novas ou alteradas. Desde a 2.36 (#442), a sessão de plano da execução de épico (marcada com o evento `epic_plan`) também aceita `text`: é o pedido de outro plano do hub.

Num projeto com o modo desligado, ou em outro ambiente, `session.start` com `autonomous: true` é recusado, e as sessões comuns seguem como sempre.

### Uso do plano (statusline do Claude Code)

O provisionamento registra `ctower statusline --v <n>` como `statusLine` no `settings.json` da pasta de configuração do Claude Code do ambiente (`CLAUDE_CONFIG_DIR` ou `~/.claude`). Para instalar ou atualizar à mão: `ctower statusline install`. Rodar de novo não muda nada; se já havia um `statusLine` de outra origem, ele passa a rodar dentro do nosso (fica em `~/.config/ctower/statusline-chain.json`) e a saída dele continua aparecendo.

A cada atualização de uma sessão interativa (do Control Tower ou aberta direto no terminal), o comando grava `~/.local/share/ctower/usage/<session_id>.json` (0600) só com os campos de uso: modelo, esforço, custo estimado pelo cliente, janela de contexto, cache de prompt e as janelas do plano (5h e semanal). Ficam de fora a pasta de trabalho, o transcript e os dados do repositório. Arquivos sem atualização há 30 dias são apagados. O statusline não roda em `claude -p`.

O `ctowerd` lê a conta do ambiente com `claude auth status` (relida a cada 5 minutos) e expõe `session.usage` (última leitura da sessão, ou `null`), `account.get` (conta, saúde do statusline e o plano pelas sessões do ambiente) e `env.statusline.install`. O `env.info` traz a saúde do statusline (instalado, versão, se encadeia outro). Ligado a um hub, o ambiente envia a conta e a leitura mais recente quando mudam; o hub agrupa os ambientes pela conta em `hub.plan.accounts` (docs/hub.md).

**Login por token** (`CLAUDE_CODE_OAUTH_TOKEN`, gerado por `claude setup-token`): o `claude auth status` responde `loggedIn: true` com `authMethod: "oauth_token"`, mas sem `orgId` nem `email`, e a conta ficaria desconhecida. Nesse caso, o `ctowerd` usa a conta declarada nas variáveis `CTOWER_CLAUDE_ORG_ID` e `CTOWER_CLAUDE_EMAIL` do processo dele (#179). Copie os dois valores do `claude auth status` de um ambiente com login normal na mesma conta (`claude auth status | jq -r '.orgId, .email'`): com os mesmos valores, a chave é a mesma e o hub junta as leituras. Sem login, a conta declarada não vale; com a conta na saída do `claude auth status`, a da saída vence. O ambiente autônomo em container passa as duas variáveis pelo compose ([ambiente-autonomo.md](ambiente-autonomo.md)).

Regra do reset: com `agora >= resets_at`, a janela já renovou; o percentual antigo não é mostrado nem usado em alerta até chegar leitura nova.

## Diagnóstico

Diagnóstico: `ctower status`; reiniciar com sessões vivas exige `ctower restart --force`.

### Recursos da máquina

`env.resources` (protocolo 2.32, atrás da capacidade `resources` do `env.info`; também pelo canal do hub, `hub.env.call`) devolve o estado físico do ambiente (épico #376), no tipo `EnvResources`:

- `machine`: SO, kernel, arquitetura, hostname, uptime, load average, CPU (núcleos e uso em %), memória, swap e os volumes que o Control Tower usa (`MachineResources`). Cada volume traz os papéis (`worktrees`, `config`, `docs`, `root`), sem repetir o ponto de montagem. No WSL, `virtualized: "wsl"`: memória e discos são os da VM. Lido a cada chamada.
- `ct_usage`: o disco ocupado pelo Control Tower, em bytes, por categorias que somam o total: `worktrees` (tudo sob `worktrees_root`, sem os `target/`), `target` (o `target/` na raiz de cada worktree) e `transcripts` (os backups em `<data>/transcripts` e as pastas de transcript do Claude Code das worktrees e do gestor). Conta o tamanho alocado no disco, como o `du`, sem seguir links. Medir varre as pastas, então o `ctowerd` mede em segundo plano logo depois do boot e a cada `[resources].usage_interval_minutes`; a chamada só devolve a última medição, com `measured_at` e `duration_ms`. Antes da primeira medição, ou com o intervalo em `0`, vem `null`. A idade é `collected_at - measured_at` (os dois no relógio do ambiente).
- `sessions`: uma linha por sessão viva, com o id, o projeto, a issue (`issue`, a chave no rastreador), o agente e o estado, e a soma da árvore de processos a partir do PID da PTY (o agente e tudo o que ele abriu): `processes`, `cpu_pct` (em % de um núcleo, passa de 100 com mais de um núcleo ocupado; `null` até a segunda amostra) e `memory` (soma do RSS; páginas compartilhadas contam em cada processo). Sessão sem PTY neste `ctowerd` sai com `pid` e `usage` nulos.

Na UI, a seção **Recursos** do detalhe do ambiente (#381) mostra isso em cartões: Sistema (com o aviso da VM no WSL), CPU, Memória, Discos (uma barra por volume, com os papéis), Uso pelo Control Tower (com a idade da medição e o atalho para Manutenção › Limpeza) e Sessões (CPU e memória por sessão viva, da que usa mais memória para a que usa menos, e cada linha abre a sessão). A seção relê o `env.resources` a cada 5 s enquanto está na tela e a janela está visível. Também aparece na web, onde a leitura passa pelo `hub.env.call`. O disco fica em aviso abaixo de 15% ou de 20 GB livres e em crítico abaixo de 5% ou de 5 GB. A memória fica em aviso a partir de 90% usada e em crítico a partir de 97%. Um ambiente sem a capacidade `resources` mostra "atualize o ambiente para ver os recursos", com o atalho para Atualização.

Ligado a um hub, o `ctowerd` também envia um retrato compacto (a `machine` e o `ct_usage`, sem as sessões) no primeiro envio depois do boot e a cada `[resources].report_interval_minutes` (padrão 5, `0` desliga). O hub guarda o último e o mostra em `HubEnv.resources` (docs/hub.md, "Recursos das máquinas").

## Logs

O `ctowerd` e o `cthubd` escrevem o log em três lugares. O stderr de sempre vai para o journald no Linux/WSL (`journalctl --user -u ctowerd`, `journalctl --user -u cthubd`) e para `~/Library/Logs/ctowerd.log` e `~/Library/Logs/cthubd.log` no macOS, pelo launchd. O segundo é um arquivo JSONL com rotação por tamanho, com uma linha por evento: `{id, ts, level, target, message, fields}`. No Linux/WSL ele fica em `~/.local/state/ctower/logs/ctowerd.jsonl` e `cthubd.jsonl` (`$XDG_STATE_HOME`). No macOS fica em `~/Library/Logs/ctower/`. Com `CTOWER_DATA_DIR` ou `CTHUB_DATA_DIR` definidos, vai para `<data>/logs`. O tamanho e a quantidade de arquivos vêm da tabela `[logs]` do `config.toml` de cada daemon. Tokens e secrets (tokens do GitHub e do GitLab, `Bearer …`, `token=…`, chaves age, JWT e os tokens de 64 hex do Control Tower) saem como `***` antes de gravar e de novo ao ler.

O terceiro é o **log diário** (#243): `<pasta>/ctowerd.AAAA-MM-DD.log` e `cthubd.AAAA-MM-DD.log` (datas em UTC), na mesma pasta do `.jsonl`, que muda de arquivo à meia-noite e guarda os últimos `retention_days` dias (padrão 7; `0` desliga). Tem o formato do stderr, com a máscara de secrets aplicada. No LaunchAgent do macOS, `CTOWER_LOG_STDERR=off` cala o stderr quando o log diário abriu, porque o arquivo do launchd não rotaciona: ele fica só com as mensagens do `/bin/sh` de partida e com pânicos. Sem `CTOWER_LOG_STDERR=off` (ou se o arquivo diário não abrir) o stderr segue ligado.

**Formato e spans.** `CTOWER_LOG_FORMAT=json` troca o texto do stderr e do log diário por um objeto JSON por linha. Os eventos de dentro de um span levam o contexto: `session{id, project, item}` no início da sessão (`launch`), nos hooks (`/hooks`, `/hooks/permission`) e no MCP (`project` é `owner/repo` e `item` o número da issue), e `rpc{method, req_id, session}` no despacho de cada requisição do WebSocket (`session` só quando os parâmetros trazem `session_id`). No texto, os spans vêm antes da mensagem (`session{id="…" project="…" item=7}: …`). No JSON, ficam em `span` (o mais interno) e `spans` (da raiz à folha); para uma sessão, `jq 'select(.spans[]?.id == "<id>")' ctowerd.2026-11-27.log`. No `.jsonl` da UI, os campos dos spans entram em `fields` como `session.id`, `session.project`, `rpc.method`…, e a busca da tela Logs (`q`, com o id da sessão) já isola uma sessão. Os spans são de nível `info`: com `RUST_LOG=warn` ou mais restritivo, os eventos perdem esse contexto.

**Contadores.** `GET /status` (token de UI) traz, além de `live_sessions` e `interrupted`, o objeto `counters`: `live_sessions` (quantas), `outbox_pending` (mudanças esperando o envio ao hub), `outbox_oldest_age_ms` (idade da mais antiga, `null` com o outbox vazio) e `last_sync_ok_at`/`last_sync_age_ms` (último envio que o hub confirmou; `null` se nunca ou sem hub).

A UI mostra os três logs na tela **Manutenção › Logs**, com a mesma interface: o hub, cada ambiente e a própria UI. Há filtro de nível, busca, o modo **Seguir** (as linhas novas chegam pela conexão já aberta, sem polling), **Pausar**, **Quebrar linhas**, **Copiar** (o trecho selecionado ou as linhas da tela) e **Exportar** em `.log` ou `.jsonl`. No desktop, o arquivo exportado vai para a pasta Downloads. Os atalhos são **Logs do hub** na Visão geral do Hub, **Logs do ambiente** no detalhe do ambiente e `Logs: esta UI` na paleta. O protocolo tem `logs.tail { limit, before, level, q, since, until }`, `logs.follow` e `logs.unfollow`, com o push `logs.lines`. No hub, os mesmos métodos têm o prefixo `hub.`.

O log da UI guarda `console.error` e `console.warn`, os erros não tratados, as falhas de tela (o aviso "Esta tela falhou ao abrir") e as chamadas ao protocolo que falharam. No desktop ele fica também em `ui.jsonl`, na pasta de log do app (`~/Library/Logs/<id do app>` no macOS, `%LOCALAPPDATA%\<id do app>\logs` no Windows), e mostra a execução anterior. Na web/PWA o log da UI fica só em memória. Na web, o log de um ambiente vem pelo hub (`hub.env.call` com `logs.tail`): o botão **Atualizar** traz as linhas novas, e o modo seguir de um ambiente fica no app desktop. Um ambiente desconectado aparece como "Ambiente offline".

## Atualizar

Pela UI (**Configurações → Atualizações**) ou no terminal da distro:

```sh
ctower update --check      # versão instalada × a do update_ref
ctower update              # compila, instala e reinicia (recusa com sessões vivas)
ctower update --force      # idem, encerrando as sessões vivas (voltam como interrompidas)
ctower update --rollback   # volta para a versão anterior (pela UI: env.rollback)
```

**Canal (`update_ref`, #125):**

- `release` (padrão): a tag da última release publicada no GitHub, lida da API sem token (num repositório privado, pelo `gh` autenticado). Rascunho e pre-release não contam, e um merge sem release não muda a versão oferecida. Precisa de um `update_repo` do GitHub; com outro, aponte para uma branch ou tag. Se a API não responder, a verificação falha e nada muda. Um build instalado à frente da última release espera a próxima: o `ctower update` não volta de versão.
- Uma branch (`develop`, `main`): cada merge vira atualização, e a UI avisa. Uma branch chamada `release` se escreve `refs/heads/release`.
- Uma tag (`v1.2.0`): fica nela, mesmo que seja mais antiga que a instalada.

Um `config.toml` com `update_ref = "main"` escrito continua na `main`; a UI sugere trocar para `release`. Sem a chave, vale o padrão novo.

Se o commit seguido é o da tag `vX.Y.Z` e a release tem o asset `ctower-env-vX.Y.Z-<arch>-<os>.tar.gz` (conferido pelo `.sha256`), o `ctower update` instala dele, sem Rust (precisa do `gh`). Sem asset, ou em outro commit, o build é local: um clone dedicado em `~/.local/share/ctower/update/src` (o clone de desenvolvimento não é tocado) segue o `update_ref`, e o `cargo install --locked` compila em `update/target`, com builds incrementais. A atualização roda numa unidade transitória do systemd (`ctower-update`), fora do serviço do daemon. Assim, o restart não a interrompe. Acompanhe com `journalctl --user -u ctower-update`. O andamento fica em `update/state.json` e o log em `update/update.log`.

Antes de instalar, o atualizador guarda os binários atuais em `update/prev/` e tira um snapshot do `ledger.db` (e do `hub.db` antigo, se ainda estiver no diretório do ambiente) (`VACUUM INTO`, em `update/db/`). Se o build falhar, nada muda. Se o daemon novo não responder com o commit novo em 60 s, os binários anteriores voltam, o banco também volta se o esquema tiver migrado (o banco em uso fica numa cópia `ledger.db.pre-rollback-<AAAAMMDD-HHMM>` ao lado), e o daemon reinicia. O protocolo do ambiente 2.0 tirou o papel de hub do `ctowerd`; a UI e o `ctowerd` precisam estar na mesma major.

## Limpeza do ambiente

Quando uma issue termina (work item `concluido`, PR mesclado ou fechado, ou issue fechada no espelho do GitHub), o ambiente pode limpar o que ela deixou, por etapas e nesta ordem: sessões → worktree → `target/` → branch local → branch remota (épico #284). Uma etapa só roda se a anterior terminou, e nada com mudança não commitada ou não enviada sai. O que fica aparece com o motivo.

O `ctowerd` monta o plano das limpezas pendentes no boot e a cada `check_interval_hours`, **sem apagar nada**; com `auto = true`, executa em seguida só as etapas pendentes, nunca as bloqueadas. O resumo (contagem e espaço) vai ao hub, que o mostra na tela Hub. O acionamento manual vale sempre, mesmo com o job desligado: na UI (**Manutenção → Limpeza**, por ambiente: "N limpezas pendentes · X GB", "Verificar agora" e "Limpar", tudo ou um item, e o que ficou fora do hub, com as regras de `[cleanup]` e um filtro por projeto, que o cartão **Limpeza** das Configurações do projeto abre já aplicado) ou no terminal:

```sh
ctower clean --dry-run          # o plano: pendentes, bloqueadas com o motivo e o espaço
ctower clean                    # executa as etapas pendentes
ctower clean --item 251         # só o work item da issue #251 (--repo owner/repo se ambíguo)
```

Cada execução vai para o log do daemon e para `~/.local/share/ctower/cleanup/runs.jsonl` (o que saiu, o que ficou e por quê, e o espaço liberado).

- **Worktree** (#265): o worktree do work item sai com `git worktree remove` (sem `--force`) e `git worktree prune`, levando o `target/` e os transcripts do Claude Code com backup. Fica, com o motivo, se houver sessão aberta nele, mudança não commitada (inclusive arquivo novo fora do `.gitignore`), commit não enviado (à frente do upstream, ou fora de qualquer branch remota: sem upstream, upstream apagado ou HEAD destacado), worktree travado, ou se o caminho for o clone principal ou a pasta do gestor.
- **`target/`** (#265): de um worktree que fica, sai só o `target/` (o código fica), depois de `target_idle_days` dias sem atividade e sem sessão aberta. Contam como atividade as sessões no worktree, o índice do git e as pastas do próprio `target/` (um `cargo build` à mão conta). Vale para o worktree de issue concluída que não pode sair e para o de issue ainda em andamento: este entra no plano só com a etapa `target/`, como "em andamento, worktree inativo". O `target/` precisa estar no `.gitignore` e sem arquivo versionado.
- **Branch local** (#286): depois que o worktree sai, a branch do work item sai do clone principal quando o último PR foi mesclado e a ponta local é o head do PR, ou está contida nele (cobre o squash merge, que o `git branch -d` recusa), ou quando o PR foi fechado sem merge (ou não houve PR) e a branch não tem commit fora do remoto. A remoção só vale para o SHA avaliado (`git update-ref -d`), então um commit feito entre o plano e a execução segura a branch.
- **Branch remota** (#286): `origin/<branch>` sai pela API do GitHub, com o token do GitHub do projeto (a conexão `github`, #275), quando o último PR foi mesclado ou fechado e a ponta remota é o head do PR (ninguém empurrou depois). O plano compara a referência remota local; a execução confere a ponta no GitHub na hora, apaga e roda `git fetch --prune origin`. Sem PR, ou com o sync do GitHub desativado, a remota fica. O head do PR vem do espelho do GitHub (`pr_cache.head_sha`, da mesma listagem com ETag do sync); o PR gravado antes dessa coluna é buscado uma vez na API.
- **Nunca saem**, nem a local nem a remota: `develop`, `main`, `master`, a base e as branches protegidas do projeto, `release-please--*`, a branch que é head ou base de um PR aberto e a de épico (`wip/<n>-…`) com sub-issue aberta. O que fica aparece como "`<branch>` não removida: motivo" (commit depois do head do PR, commit fora do remoto, push depois do PR etc.).
