# Hub e ambientes: plano de controle, execução e backup

O **hub** (`cthubd`) é o plano de controle: é a origem dos projetos, da configuração e das atribuições (qual ambiente executa qual projeto) e guarda a visão consolidada em `hub.db`. Ele não roda sessões, PTY, hooks nem MCP. Cada **ambiente** (`ctowerd`) só executa os projetos atribuídos a ele: puxa a configuração deles do hub, guarda em cache e funciona offline com a última versão. A execução sobe para o hub pelo outbox.

Em resumo: o `cthubd` escuta na porta 7879, com config em `~/.config/cthub/` e dados em `~/.local/share/cthub/` (seção 1). Projetos são cadastrados e atribuídos aos ambientes só no hub; o ambiente não cria nem edita projetos (seção 2). Cada ambiente se liga ao hub com `hub_url` e um token de sync (`cthubd add-env <nome>` no hub, `ctower hub set-token` no ambiente; seção 3). O hub se atualiza pela UI ou com `cthubd update` ("Atualizar o hub", na seção 1), e o `ctowerd` com `hub = true` no config (o hub antigo) recusa subir até a migração (seção 5). A UI web (PWA) no celular, por `tailscale serve` ou Cloudflare Tunnel com Access, está em [`acesso-remoto.md`](acesso-remoto.md); a operação de cada ambiente, em [`ambiente.md`](ambiente.md).

Desenho completo: `docs/superpowers/specs/2026-10-18-hub-plano-de-controle.md` (épico #183), que revisa `2026-10-16-ledger-centralizado.md` (épico #64).

> Este documento descreve o desenho do épico #183, em implementação. A instalação em uso ainda é a do #64 (`ctowerd` com `hub = true`) até rodar o roteiro da seção 5, que faz a troca.
>
> Já existe (#174): o binário `cthubd` (`serve`, `add-env`, `revoke-env`, `agent-token`, `revoke-agent-token`, `restore`), o `/sync/push`, o `/sync/query/decisions`, o `/ws` do hub (`hub.info`, `hub.status`, os `hub.*` de leitura e status manual, `github.*`), os snapshots e o sync com o GitHub de todos os projetos. O `ctowerd` só envia a um `hub_url` e recusa subir com `hub = true`.
>
> Já existe (#175): projetos com origem no hub (`hub.projects.add|update|delete`), lápide na exclusão, `config_rev` e a quarentena de push (`hub.quarantine.list|discard`). O hub ignora os atributos de projeto que os ambientes ainda enviam e não cria projeto a partir de push.
>
> Já existe (#176): atribuições no hub (`hub.assignments.list|add|remove`), com o estado derivado do relato do ambiente; `hub.projects.list` traz as atribuições.
>
> Já existe (#177): o pull da configuração (`GET /sync/config`), o cache dela no `ledger.db` do ambiente, a aplicação das atribuições (clone ou validação em `repos_root`) e o relato ao hub pelo outbox.
>
> Já existe (#178): o ambiente sem cadastro próprio. `projects.add|update|delete` (e `projects.parse_url`) saíram do `/ws` do `ctowerd`, e o hub é obrigatório para iniciar sessões (seção 3).
>
> Já existe (#179): a poda dos dados de execução no ambiente depois do ack do hub (seção 4).
>
> Já existe (#180): a UI com conexão própria com o hub (seção 1, "Ligar a UI ao hub"), a tela **Hub** (cadastro, atribuições, ambientes, avisos, quarentena e as conexões, inclusive a `github`, de onde vem o token do GitHub do hub) e, em cada ambiente, a revisão e a idade da configuração e os projetos fora do hub.
>
> Já existe (#181): a instalação do hub (`provision.sh --hub`, ou `--hub --env` na máquina única, já ligados), a unidade systemd e o LaunchAgent do macOS, o binário do `cthubd` para Linux na release e o `cthubd update`, com snapshot do `hub.db` e rollback (seções 1 e "Atualizar o hub").
>
> Já existe (#199, épico #205): o `cthubd` embute a UI web (PWA) e serve, com `[web] enabled = true`, o bundle (`/`, `/assets/*`) e o `/web/ws` com a lista de permissões da web (seção "UI web"). Por isso o **Node ≥ 20 com npm** passou a ser requisito do hub: o `provision.sh --hub` e o `cthubd update` geram o bundle antes de compilar.
>
> Já existe (#200): o login web com o token de UI (cookie `ct_web`, `/web/login|logout|me`), validade, revogação (`hub.web.sessions.*`, `cthubd web revoke-all`), bloqueio após falhas, o Cloudflare Access e o `tailscale serve` como porta a mais e o `404` em `/ws`, `/sync/*` e `/agent/v1/*` para o que vem pela Cloudflare (seção "UI web").
>
> Já existe (#203): a PWA instalável (manifest, ícones e um service worker que guarda só o shell) e as notificações Web Push do hub, com a tela Hub › Dispositivos (seção "Web Push", em "UI web").
>
> Já existe (#198, fase 2 do épico #205): o canal reverso `/sync/channel`, que o `ctowerd` abre com o hub; o hub chama por ele os métodos da lista do canal e recebe os pushes do ambiente em tempo real, e `hub.envs.list` mostra `online` (seção 3, "Canal reverso"). Hub 1.4.
>
> Já existe (#343, fase 2 do épico #205): `hub.env.call` no `/ws` e no `/web/ws`, os pushes `env.push` e `env.online` no navegador e as ações de sessão pela PWA (iniciar, retomar, encerrar, ligar o Remote Control, marcar decisões como revisadas); o `env_stale` da Web Push passa a ser o do canal, em tempo real.
>
> Já existe (épico #353): projetos Jira + GitLab (rastreador e forja no cadastro, ambiente de sync, `tracker_status`, regras do agente e sprints do espelho; seção "Projetos"). Hub 1.5 e ambiente 2.4: a UI só oferece o cadastro Jira + GitLab com hub 1.5 ou maior. Na UI web, as regras do agente são só leitura (`hub.rules.get`, `hub.rules.history`, `hub.rules.proposals.list` e o push `hub.rules.changed`); editar, importar e decidir propostas ficam no desktop.
>
> Já existe (épico #460): projetos GitLab + GitLab, com issues e repositório no mesmo projeto do GitLab (seção 2, "Projetos"; spec `docs/superpowers/specs/2026-12-21-rastreador-gitlab.md`). Hub 1.39 e ambiente 2.37: a UI só oferece as issues no GitLab com hub 1.39 ou maior. **Atualize os ambientes antes de atribuir a eles um projeto desses**: um ambiente anterior ao 2.37 não conhece o rastreador `gitlab`, e a leitura da configuração inteira do hub falha nele.
>
> Já existe (#457, épico #456): o status `aguardando_epico` ("aguardando o épico"), da sub-issue com PR mesclado na branch do épico, à espera do merge do épico na base. Não conta como atenção nem como item parado na saúde. Hub 1.7 e ambiente 2.5: **atualize o hub antes dos ambientes**, porque um hub anterior ao 1.7 não interpreta `aguardando_epico` nos eventos de status vindos do ambiente.
>
> Já existe (#440, épico #445): docs dos projetos fora do repositório — `docs_dir` no hub, `docs` no projeto (`hub.projects.add|update`, entregue pelo `GET /sync/config`), `docs_root` no ambiente e a estrutura `_projeto/` e `epicos/<n>-<slug>/` (seção 2, "Docs dos projetos"). Hub 1.8 (`HubProject.docs`, `HubInfo.docs_dir`) e ambiente 2.6 (`Project.docs`, `env.info.docs`). #441: sessões com `CT_DOCS_DIR`, `CT_EPIC_DOCS_DIR` e `--add-dir`, e o aviso `docs_unreachable` (ambiente 2.7, `env.info.docs.warning`). #444: na UI, os docs na edição do projeto, "Abrir pasta de docs" no projeto e no épico (ambiente 2.8, `docs.dir`), o aviso `docs_unreachable` na faixa "Precisa de você" e o bloco "Docs dos projetos" em Manutenção › Backup. #442: backup dos docs (hub 1.9). #167: visualizador de markdown dos arquivos da sessão e da pasta de docs (ambiente 2.14, `file.read`, `files.shared`, `docs.list` e `share_file` no MCP). #168: visualizador de diff do código da worktree do work item (ambiente 2.15, `git.diff`, `git.diff_file` e `git.commits`).
>
> Já existe (#434): "Ver issue" na aba do item — `hub.workitem.body { owner, repo, number }` devolve `{ title, body, format, url }` com a descrição lida no rastreador na hora, sem gravar nada (nem espelho, nem ledger, nem cache). GitHub pela API, com o token do hub; Jira pelo ambiente de sync do projeto (método `tracker.issue_body` do canal reverso, com o `jira issue view`), e o hub converte a descrição (wiki markup do Jira Server/DC ou ADF do Cloud) para Markdown em memória. Também no `/web/ws`. Hub 1.10 e ambiente 2.9: projeto Jira pede o ambiente de sync online e atualizado.
>
> Já existe (#130, épico #136): feedback de review dos PRs abertos dos work items no espelho. O sync do GitHub (no hub e no ambiente) lê pelo GraphQL as threads de review **não resolvidas** (arquivo, linha, autor, `authorAssociation`, corpo e URL do primeiro comentário e o número de respostas) e os reviews vigentes que pedem mudanças (`CHANGES_REQUESTED`), em `pr_review_item`. Só relê o PR aberto cujo `updated_at` (da listagem de PRs com ETag que o sync já faz) mudou desde a última leitura, guardada em `pr_cache.reviews_updated_at`. Autor que não é `OWNER`, `MEMBER` nem `COLLABORATOR` vem marcado como externo (`external`). Leitura: `hub.workitem.pr_feedback { owner, repo, number }` → `{ prs: PrFeedback[], checks: PrChecks[] }` (`HubPrFeedback`; hub 1.22, `checks` e o `/web/ws` desde o 1.30), e `pr_feedback` / `pr_feedback_for_work_item` no `Ledger` e no `Hub`. O texto dos comentários é de terceiros: quem o repassa ao agente põe entre delimitadores, como dado.
>
> Já existe (#131, épico #136): checks e threads na revisão do item. Na aba do item (seção "Checks e review", só com PR aberto no espelho) e no cartão Revisões da Visão geral do projeto ("Checks e review do PR", recolhido; só lê ao abrir), a UI mostra, por PR aberto, os checks do head com a situação (com o aviso quando são de um commit anterior ao head atual) e as threads não resolvidas agrupadas por arquivo, com os pedidos de mudança. Cada thread tem a caixa de seleção do envio ao agente (#132); as de autor externo começam desmarcadas e vêm com a marca "externo". O check falho do Actions tem "Ver log": `hub.workitem.check_log { owner, repo, number, job_id }` → `HubCheckLog { pr_number, job_id, name, url, text }` baixa na hora, com o token do hub, os últimos 64 KiB do log do job e devolve as últimas 200 linhas; `text: null` quando o log não existe mais ou o token não alcança. Só aceita um `job_id` que está nos checks do espelho de um PR aberto do item (não lê logs arbitrários) e nada do log é gravado (nem `hub.db`, nem ledger, nem a UI fora da tela aberta). Commit status (sem job do Actions) mostra só o link da página do check. Tudo também na web/PWA, pelo hub; com o hub fora do ar ou anterior ao 1.30, a seção some da aba do item e o cartão explica o motivo.

> Já existe (#132, épico #136): "Enviar ao agente". Abaixo dos checks e das threads (aba do item e cartão Revisões), o botão monta um pedido único: a instrução fixa ("Corrija e responda nas threads."), os checks falhos do head atual de cada PR aberto (nome, página e as últimas 40 linhas do log, lidas na hora por `hub.workitem.check_log`) e as threads marcadas (arquivo, linha, autor, URL e texto), com o log e os comentários entre `<<<DADOS>>>` e `<<<FIM DOS DADOS>>>`, no formato do `ct_ledger::feedback_text`. Comentário externo só entra se a pessoa marcar a thread. A pessoa revisa e pode editar o texto, e escolhe o destino: a sessão viva do item (`session.feedback` no ambiente), a última sessão retomada com o pedido (`session.resume`) ou uma sessão nova (a modal de início, com o pedido no prompt). O ambiente grava o evento `pr_feedback_sent` no work item, com o resumo e sem o texto; ele chega à linha do tempo pelo sync. Pede ambiente 2.30 (com um anterior, a sessão viva e a retomada ficam desligadas com o motivo); na web/PWA vai pelo canal do hub.

> Já existe (#134, épico #136): o mesmo para o MR do GitLab. O ambiente de sync do projeto lê, pelo glab, o pipeline do head e as discussões não resolvidas dos MRs abertos (veja "GitLab" em docs/ambiente.md) e os manda no `pr_mirror` (campo `feedback`: os checks do head e o review do MR, a fotografia inteira; ausente num ambiente anterior, o hub mantém o que tinha). O hub aplica no `pr_checks` e no `pr_review_item`, as mesmas tabelas do GitHub: `hub.workitem.pr_feedback`, a revisão do item, a Sala de controle e o piloto automático leem igual. "Ver log" no job falho do MR: o `hub.workitem.check_log` confere o job nos checks do espelho e pede ao ambiente de sync o fim do log (`tracker.check_log` no canal reverso), sem gravar nada; hub 1.31 e ambiente 2.31. A discussão geral do MR (sem arquivo) aparece em "(comentários gerais do MR)".

> Já existe (#148): "Adicionar issue pelo ID" num projeto Jira — `hub.tracker.add_issue { owner, repo, key }` traz ao espelho uma issue que está fora do JQL do cadastro. `key` aceita `ACME-123`, `acme-123`, só o número (`123`, string ou número) ou o link `…/browse/ACME-123`, normalizados com a chave do projeto. O hub não alcança o Jira: repassa ao ambiente de sync do projeto (método `tracker.add_issue` do canal reverso, como o "Ver issue"), que lê a issue e os pais dela (o épico, pelo Epic Link ou pelo `parent`, e a história de uma sub-task) com `jira issue view`, grava no próprio espelho e envia o outbox ao hub antes de responder. As linhas chegam ao hub como `issue_mirror`, pelo canal de sempre. Resposta: `{ key, number, title, already, ancestors, work_item, warning }` (`TrackerIssueAdded`): `already` = já estava no espelho e o Jira não foi chamado; `ancestors` = pais gravados junto; `work_item` = já tem work item (fica no espelho pelo `jira:pinned`); `warning` = um pai não foi lido (a issue foi gravada mesmo assim). Não há lista própria de issues adicionadas: sem work item, a issue sai na próxima reconciliação com poda (ver "JQL e poda do espelho"). Erros, cada um com a sua mensagem (`-32000`): chave inválida, chave de outro projeto (digitada ou a issue movida no Jira), issue que não existe (404), tipo ignorado pelo mapa de tipos, credencial que falhou ou senha recusada (401); projeto GitHub, projeto sem ambiente de sync e ambiente offline (`-32030`) também. Também no `/web/ws`. Hub 1.12 e ambiente 2.12.
>
> Já existe (épico #460): "Ver issue" e "Adicionar issue pelo ID" também no projeto GitLab, pelo ambiente de sync. O `key` aceita `acme/acme-web#12`, `#12`, `12` ou o link `…/-/issues/12` (ou `/-/work_items/12`); a issue vem com até 3 pais da hierarquia. A descrição do GitLab já é Markdown. Referência de outro projeto, issue inexistente ou sem acesso e label `ignore` têm mensagem própria.
>
> Já existe (épico #224, #235 a #238): conexões externas (GitHub, GitLab e Jira) cadastradas uma vez no hub e referenciadas pelos projetos (seção 2, "Conexões"), a migração dos cadastros antigos para elas (#237), a tela **Hub › Conexões** e o resolvedor de credencial do ambiente para Jira e GitLab, com comando, secret do hub ou arquivo (#274). A sobrescrita de credencial por conexão se edita no ambiente, em Configurações › Ambiente › Credenciais das conexões (#276), e o token do GitHub vem da conexão, no hub e no ambiente (#275, #276). O cadastro do projeto Jira e GitLab só referencia a conexão: `url`, `host`, `credential_cmd` e `config_file` saíram dele, e o sync, as sessões, os templates e os links leem a conexão (#277).
>
> Já existe (#182): `cthubd migrate`, que troca o hub antigo pelo `cthubd` (seção 5). **Não atualize o `ctowerd` da máquina do hub antes de migrar**: o novo recusa subir com `hub = true`.

```
                cthubd (Mac mini) — hub.db, snapshots
        │ GET /sync/config (só o atribuído)     ▲ POST /sync/push (outbox)
        │ /sync/channel: chamadas ↓, pushes ↑    │ (WebSocket aberto pelo ctowerd)
        ▼                                        │
  ctowerd (WSL)        ctowerd (notebook)        ctowerd (Mac mini, ao lado do cthubd)
```

## 1. Instalar o hub

O `cthubd` tem config e dados próprios:

- config: `~/.config/cthub/config.toml` (`CTHUB_CONFIG_DIR`), com `ui.token` e, de instalações anteriores às conexões, o `github.token`, que só vale como fonte `file` da conexão `github` criada a partir dele (seção 2, "Conexões");
- dados: `~/.local/share/cthub/` (`CTHUB_DATA_DIR`), com `hub.db` e `backups/`.

```toml
# ~/.config/cthub/config.toml
name = "mac-mini"                    # vazio = nome da máquina
port = 7879                          # padrão; CTHUB_PORT sobrepõe
bind = "100.x.y.z"                   # IP Tailscale; 127.0.0.1 fica sempre no ar
test_mode = false                    # hub de teste: barra do topo roxa na UI (docker/test, #176)
gh_sync_interval_secs = 180          # 0 desliga o sync periódico com o GitHub ("Sincronizar este projeto" continua)
backup_dir = "/Volumes/Backup/cthub" # vazio = ~/.local/share/cthub/backups
backup_interval_hours = 6            # 0 desliga
backup_keep = 28
secrets_snapshot_dir = ""            # snapshots cifrados de secrets; vazio = backup_dir em vigor
docs_dir = ""                        # pasta única dos docs dos projetos (#440); vazio = desligada
docs_backup_interval_hours = 24      # pacote completo dos docs (#442); 0 desliga
docs_backup_keep = 7                 # pacotes dos docs mantidos (local e remoto), à parte do backup_keep
docs_backup_max_mb = 1024            # acima disso (soma dos arquivos) o backup dos docs não roda e avisa
recovery_reverify_days = 90          # lembrete para verificar a chave de recuperação; 0 desliga

[logs]                               # log em arquivo para a tela Logs da UI (#65); o stderr segue no journald/launchd
dir = ""                             # vazio = ~/.local/state/ctower/logs/cthubd.jsonl (~/Library/Logs/ctower no macOS; <CTHUB_DATA_DIR>/logs se definido)
max_file_mb = 10                     # tamanho de cada arquivo antes de rotacionar; 0 desliga o arquivo
max_files = 5                        # arquivos guardados, contando o atual
retention_days = 7                   # dias do log diário (cthubd.AAAA-MM-DD.log); 0 desliga; veja docs/ambiente.md, "Logs"

[web]                                # UI web (PWA), #199 e #200; veja "UI web" abaixo
enabled = false                      # `/`, `/assets/*` e `/web/*` desligados (404) por padrão
origins = []                         # Origin aceitos no /web/ws e nos POST /web/*; vazio = http://127.0.0.1:<port> e http://localhost:<port>
session_days = 30                    # validade absoluta da sessão web (cookie ct_web)
idle_days = 7                        # dias sem uso até a sessão web vencer

[web.cloudflare]                     # opcional: Cloudflare Access na frente do hub
team_domain = "minha-equipe.cloudflareaccess.com"
aud = "<AUD da aplicação no Access>"
emails = ["eu@exemplo.com"]

[web.tailscale]                      # opcional: tailscale serve na frente do hub
logins = ["eu@github"]

[web.push]                           # Web Push da PWA (#203); veja "Web Push" abaixo
enabled = true                       # com [web] enabled; a chave VAPID nasce no primeiro serve
env_stale_minutes = 30               # ambiente sem canal reverso e sem sync há mais que isso avisa (com canal: fechado há 1 min); 0 desliga
subject = ""                         # sub do JWT VAPID (mailto: ou https://); vazio = 1º e-mail do Access ou 1º origin https://

[health]                             # limiares dos sinais de saúde (hub.health.get)
stale_days = 3                       # em execução/revisão sem atividade; crítico em stale_critical_days (7)
waiting_hours = 24                   # aguardando você; crítico em waiting_critical_hours (72)
blocked_days = 2                     # bloqueado; crítico em blocked_critical_days (7)
paused_days = 14                     # pausado (só informativo)
pr_stale_days = 3                    # PR aberto sem atualização; crítico em pr_stale_critical_days (7)
decision_review_days = 3             # decisão autônoma sem revisão; crítico em decision_review_critical_days (7)
failed_sessions_critical = 3         # sessões falhas em 24 h no mesmo item (1 já é aviso)
interrupted_hours = 1                # sessão interrompida; crítico em interrupted_critical_hours (24)
p0_idle_hours = 24                   # P0 sem andamento; crítico em p0_idle_critical_hours (72)
untriaged_info = 10                  # issues abertas sem prioridade no projeto (informativo)
env_silent_hours = 1                 # ambiente com pendências sem enviar; crítico em env_silent_critical_hours (24)
tracker_sync_minutes = 15            # projeto Jira ou GitLab sem sync do ambiente de sync; crítico em tracker_sync_critical_hours (24)
disk_free_pct = 15                   # volume com menos que isso livre (%) ou que disk_free_gb (20 GB): disco baixo; o que disparar primeiro
disk_free_gb = 20
disk_free_critical_pct = 5           # crítico: menos que isso livre (%) ou que disk_free_critical_gb (5 GB)
disk_free_critical_gb = 5
memory_used_pct = 90                 # memória usada (% do total): memória alta; crítico em memory_used_critical_pct (97)
memory_used_critical_pct = 97
```

**Sync do hub com o GitHub (#422):** o projeto que falha no ciclo periódico espera o próprio backoff (o intervalo dobra até 15 min), sem atrasar os outros. "Sincronizar este projeto", no app desktop, chama `hub.projects.sync { owner, repo }` (hub 1.35) junto com o `sync.now` dos ambientes: o hub busca só aquele projeto na hora, sem olhar o backoff, e a árvore é relida ao terminar. Num projeto Jira, o ambiente de sync envia o que leu ao hub antes de responder (ambiente 2.35).

Os sinais são calculados a cada leitura, sem tabela própria (spec do gestor §5). O GitHub conta como sem sync depois de 3 × `gh_sync_interval_secs` sem sucesso ou com erro no último sync. Um projeto Jira ou GitLab (sincronizado pelo ambiente de sync, não pelo hub) dá `rastreador_sem_sync` quando não tem ambiente de sync, quando o último sync bem-sucedido relatado é mais velho que `tracker_sync_minutes` ou quando o último ciclo terminou com erro; o detalhe cita o ambiente e o erro. `disco_baixo` (um por volume, com os papéis que ele atende e quanto está livre) e `memoria_alta` vêm do último retrato dos recursos de cada ambiente e da máquina do próprio hub, lida a cada consulta (GB = 1024³ bytes); um retrato recebido há mais de `env_silent_critical_hours` (24 h) não gera sinal. A janela não é a `env_silent_hours`, porque o `ambiente_mudo` só aparece com pendências e o ambiente pode enviar o retrato a cada `[resources].report_interval_minutes`, acima de uma hora.

**Requisitos do hub:** Rust (rustup) para compilar e **Node ≥ 20 com npm** para o bundle da UI web que o `cthubd` embute (`npm ci` e `npm run build:web` em `ui/`, que geram `ui/dist-web`). O `provision.sh --hub` instala o Node se faltar (NodeSource no Linux, `brew install node` no macOS) e, com `--skip-packages`, recusa seguir sem ele, antes de instalar qualquer coisa. Um `cargo build` sem `ui/dist-web` (desenvolvimento, `ci.yml`) embute uma página de aviso no lugar da UI; com `CTHUB_WEB_REQUIRED=1` (o `provision.sh`, o `cthubd update` e a release) a falta do bundle faz o build falhar.

### UI web (`[web]`)

Com `[web] enabled = true`, o hub serve a UI web embutida no binário (a mesma versão dele) e o `/web/ws`. Para abrir a PWA no celular fora da máquina do hub (`tailscale serve` ou Cloudflare Tunnel com Access, com o roteiro de verificação), veja [`docs/acesso-remoto.md`](acesso-remoto.md).


- **Bundle:** `/` e qualquer caminho de navegação devolvem o `index.html` (rotas da UI), e os arquivos do bundle saem como estão. Os assets com hash no nome (`/assets/*`) vão com `Cache-Control: public, max-age=31536000, immutable`; o `index.html`, o `sw.js`, o `manifest.webmanifest` e os demais arquivos sem hash, com `no-cache` (e `ETag`). Um `/assets/*` que não existe é `404`, e os caminhos do hub (`/ws`, `/web/*`, `/sync/*`, `/agent/*`, `/healthz`) nunca viram o `index.html`. As respostas levam `Content-Security-Policy`, `X-Content-Type-Options: nosniff` e `Referrer-Policy: no-referrer`.
- **`/web/ws`:** o mesmo JSON-RPC do `/ws`, mas só com os métodos da lista da web (leituras, inclusive `hub.rules.get|history|proposals.list`, `hub.workitem.set_status|set_priority|set_model`, `hub.proposals.decide`, `hub.ideas.decide`, `hub.web.sessions.list|revoke`, `hub.push.*` e `hub.env.call`, só com os métodos da lista do canal; spec da PWA §4 e §5.4). Os demais respondem `-32601` "método indisponível na web", inclusive os sensíveis (`hub.secrets.set|delete`, `hub.recovery.generate|verify`, `hub.projects.delete`), que seguem só no `/ws` com o token de UI; `hub.rules.set|import|proposals.decide` (regras do agente, épico #353) também ficam fora. Os pushes repassados são `hub_sync_status`, `hub.proposals.changed`, `hub.rules.changed`, `env.online` e `env.push`.
- **Upgrade:** exige `Origin` igual a um item de `origins` (ausente ou outro: `403`), recusa `Authorization` (`400`: o caminho com token é o `/ws`), a identidade do proxy, se configurado (`403`), e a sessão web (`401`). A conexão confere a sessão a cada mensagem e a cada 30 s: revogada ou vencida, ela fecha (código `4401`).

#### Login web (#200)

- **Login:** `POST /web/login { "token": "<ui.token>" }` (JSON, até 4 KiB) com `Origin` da lista. O token é o mesmo `~/.config/cthub/ui.token` do app desktop, comparado em tempo constante; ele não volta em resposta, erro nem log. Certo, a resposta é `{ "expires_at", "authenticated": true }` com `Set-Cookie: ct_web=<id>.<segredo>; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=<session_days>`. O `hub.db` guarda só o SHA-256 do segredo (tabela `web_session`). Errado: `401`.
- **Validade:** `session_days` (30) absolutos e `idle_days` (7) sem uso; o último uso é gravado no máximo uma vez por minuto.
- **Bloqueio:** contador global (atrás de proxy, o IP visto é sempre `127.0.0.1`). Da 5ª falha seguida em diante, o login fica bloqueado por 1 min, dobrando a cada nova falha até 1 h (`429` com `Retry-After`; durante o bloqueio, nem o token certo entra). Um acerto zera. Cada falha vai ao log com a identidade do proxy. O bloqueio vale só para o `/web/login`: o `/ws`, o sync e as sessões já abertas seguem.
- **`GET /web/me`:** `{ authenticated, identity, expires_at }`, para a PWA escolher entre a tela de login e o shell.
- **Sair e revogar:** `POST /web/logout` (com `Origin`) revoga a sessão do cookie e o apaga. `hub.web.sessions.list` (id, criação, último uso, expiração, identidade do proxy, agente do navegador e `current`, a da própria conexão) e `hub.web.sessions.revoke { id }` ou `{ all: true }` (`{ revoked }`) ficam no `/ws` e no `/web/ws`. Na linha de comando, `cthubd web revoke-all` revoga todas direto no `hub.db`, com o hub no ar ou parado. **Trocar o `ui.token` não derruba as sessões web:** revogue. O `cthubd restore` revoga todas depois de trocar o banco (o snapshot pode trazer sessões já revogadas).
- **Proxy como porta a mais:** com `[web.cloudflare]` ou `[web.tailscale]`, toda rota web (o bundle, `/web/*` e o `/web/ws`) exige uma identidade válida de um deles (`403`, sem o motivo na resposta; o motivo vai ao log), **e** o `/web/ws` exige também o cookie. O token de UI continua exigido para criar o cookie. Sem nenhum proxy configurado, vale só o cookie (uso local ou em LAN confiável). Um proxy configurado pela metade (sem `aud`, sem `emails`, sem `logins`) impede o hub de subir.
  - **Cloudflare Access:** `Cf-Access-Jwt-Assertion` com um JWT RS256 assinado por uma das chaves de `https://<team_domain>/cdn-cgi/access/certs` (cache de 1 h, recarregado quando aparece um `kid` desconhecido, no máximo a cada 30 s), `iss = https://<team_domain>`, `aud` contendo o `aud` configurado, `exp` e `nbf` válidos e `email` em `emails` (sem diferença de maiúsculas).
  - **`tailscale serve`:** `Tailscale-User-Login` só vale com a conexão vinda do loopback e sem nenhum header `Cf-*` (o `cloudflared` também fala do loopback), e o login precisa estar em `logins`. Fora disso, o header é ignorado.
- **Vindo pela Cloudflare:** com `Cf-Connecting-IP`, `/ws`, `/sync/*` e `/agent/v1/*` respondem `404`, com ou sem `[web.cloudflare]`: o app desktop e os ambientes usam o Tailscale ou a LAN. Só as rotas web respondem.
- Um `cthubd` compilado sem o bundle avisa no log ao subir com a web ligada e serve a página "bundle web ausente".

#### PWA instalável e Web Push (#203)

- **Instalável:** o bundle web leva `manifest.webmanifest` (nome "Control Tower", `display: standalone`, ícones 192 e 512 e o maskable, gerados por `npm run pwa:icons` em `ui/` a partir do desenho de `ui/src-tauri/icons/icon.svg`) e o `sw.js`. O service worker guarda só o shell (o `index.html`, os arquivos do build e os ícones), com uma versão de cache por build; nunca guarda o `/web/*` (login, `/web/ws`), o `/ws`, o `/sync/*`, o `/agent/*` nem dados. Sem rede, a PWA abre o shell e mostra "hub indisponível".
- **Chave VAPID:** par P-256 gerado no primeiro `serve` com `[web] enabled` e `[web.push] enabled`, em `~/.config/cthub/vapid.key` (0600, fora do `hub.db` e dos snapshots). Apagar o arquivo gera outra chave no próximo `serve`: as inscrições antigas param de receber (o serviço recusa e, com 10 falhas, a inscrição é desativada) até cada aparelho ativar de novo em Hub › Dispositivos.
- **Inscrições:** uma por dispositivo no `hub.db` (tabela `push_subscription`), presa à sessão web que a criou. **Revogar a sessão web apaga as inscrições dela** (revogar uma, revogar todas, `/web/logout`, `cthubd web revoke-all` e o `cthubd restore`). Na resposta `404`/`410` do serviço de push a inscrição é apagada; outras falhas contam, e com 10 seguidas ela é desativada (reativar = ativar de novo no aparelho). No máximo 50 dispositivos.
- **Eventos**, escolhidos por dispositivo (todos ligados ao inscrever):

  | Evento | Quando | Toque abre |
  |---|---|---|
  | `needs_human` "Aguardando você" | evento `needs_human` ou `permission_request` de sessão viva **sem** Remote Control | o item na PWA |
  | `session_error` | sessão saiu com código ≠ 0 | o item na PWA |
  | `proposal_new` | proposta nova do gestor | Hub › Propostas do gestor |
  | `env_stale` "Ambiente fora do ar" | ambiente com canal reverso: canal fechado há mais de 1 min (em tempo real); ambiente sem canal desde que o hub subiu (`ctowerd` antigo): sem enviar ao hub há mais de `env_stale_minutes` | Hub › Ambientes |
  | `morning_digest` "Resumo da manhã do piloto automático" (hub 1.20, #185) | o hub gerou o resumo da manhã (dia útil, no horário da política) | Hub › Visão geral |

  Inscrições feitas antes do hub 1.20 guardaram a lista de eventos daquela época: o `morning_digest` fica desligado nelas até alguém marcá-lo em Hub › Dispositivos. O corpo do `morning_digest` leva só o nome do projeto e as contagens ("acme-web: 2 mescladas na wip, 1 bloqueada, 3 decisões para revisar, 2 à frente da base"), sem título de issue, conta nem texto do agente.

  Sessão com Remote Control nunca gera "Aguardando você" pela Web Push: o app Claude já avisa ("Push when actions required" no `/config` do Claude Code). Tudo sai do que o sync já traz: o hub varre o `hub.db` a cada 30 s e logo depois de cada `/sync/push` e de cada proposta nova. Cada notificação sai uma vez só (deduplicação em `push_sent`); um `env_stale` só se repete depois que o ambiente voltar. A primeira varredura de um hub só marca o que já existia. O corpo leva só o projeto, o número, o título do item e o tipo do evento, nunca mensagem do agente nem comando; o serviço de push do navegador (Google, Apple, Mozilla) vê só o endpoint e o tamanho (RFC 8291, `aes128gcm`, TTL de 1 h).
- **Deep link:** a notificação leva `/?go=item&project=<owner>/<repo>&n=<número>`, `/?go=hub:proposals`, `/?go=hub:envs` ou `/?go=hub` (a Visão geral, do resumo da manhã; `/?go=hub:autopilot-panel` abre o Painel do piloto) (e `https://claude.ai/code/<id>` quando a sessão tem o Remote Control ligado). O service worker foca uma janela da PWA já aberta antes de abrir outra.
- **Métodos:** `hub.push.vapid_key` (`{ key }`), `hub.push.subscribe { endpoint, keys: { p256dh, auth }, label?, events? }` (só no `/web/ws`: a inscrição fica presa à sessão web), `hub.push.list` (sem endpoint nem chaves; `current` = a inscrição da própria sessão web), `hub.push.update { id, events }`, `hub.push.remove { id }` e `hub.push.test { id }` (`{ delivered, status, removed, error }`). Com a Web Push desligada, `vapid_key`, `subscribe` e `test` respondem `-32030`.
- **Tela:** Hub › Dispositivos (grupo Acesso), no desktop e na PWA: lista, eventos de cada aparelho, testar e remover. Na PWA, "Ativar notificações neste dispositivo" pede a permissão a partir do toque.
- **iPhone e iPad:** a Web Push exige **iOS 16.4 ou mais novo**, a PWA **adicionada à tela de início** (Safari › Compartilhar › Adicionar à Tela de Início) e aberta pelo ícone, e o pedido de permissão feito por um toque (o botão "Ativar notificações neste dispositivo"). No Safari fora da tela de início a tela Hub › Dispositivos mostra essa instrução no lugar do botão. A permissão e a inscrição valem para o app instalado: remover o ícone da tela de início perde a inscrição no aparelho, e o hub a apaga quando o serviço de push responder `404`/`410`.

### Linux (systemd de usuário)

Com este repositório clonado em `~/projetos/control-tower` (ou `CTOWER_REPO`):

```bash
bash scripts/provision/provision.sh --hub          # só o hub
bash scripts/provision/provision.sh --hub --env    # máquina única: hub e ambiente, já ligados
bash scripts/provision/provision.sh                # só o ambiente (padrão, como antes)
```

`--hub` compila e instala o `cthubd` em `~/.cargo/bin`, instala `packaging/systemd/cthubd.service` em `~/.config/systemd/user/`, liga o `loginctl enable-linger` e sobe o serviço (`systemctl --user enable --now cthubd`). Um `cthubd` já no ar não é reiniciado: para aplicar um binário novo, use `cthubd update`. `--skip-packages` pula o apt, o `gh`, o rustup, o Node e o Claude Code. O hub não precisa do Claude Code, mas precisa do Node ≥ 20 com npm (o build da UI web, #199): com `--hub` o script instala o Node se faltar, gera o bundle (`npm ci` e `npm run build:web` em `ui/`) e compila o `cthubd` com `CTHUB_WEB_REQUIRED=1`. Log: `journalctl --user -u cthubd`.

Sem toolchain de Rust na máquina, use o binário da release: cada release traz `cthubd-vX.Y.Z-x86_64-linux.tar.gz` (o binário e a unidade systemd) e o `.sha256`. Copie o `cthubd` para `~/.cargo/bin/` (o caminho da unidade) e a unidade para `~/.config/systemd/user/`. O binário é compilado no runner Linux do CI (glibc dele), com a UI web embutida. O `cthubd update` compila do fonte, então precisa do Rust e do Node. Sem ele, atualize trocando o binário pelo da release nova.

**Máquina única (`--hub --env`):** o hub sobe primeiro, em `127.0.0.1:7879`, e o ambiente fica em `127.0.0.1:7878`. Antes de subir o `ctowerd`, o script gera o token de sync com `cthubd add-env <nome>` (o nome é o `env_name` do config do `ctowerd`, `--env-name` ou o nome da máquina), grava-o com `ctower hub set-token` e põe `hub_url = "http://127.0.0.1:7879"` (e `env_name`, se faltar) no topo de `~/.config/ctower/config.toml`. Também gera o token de agente (`cthubd agent-token`) e o grava com `ctower hub set-agent-token`. Rodar de novo não gera outros tokens nem reescreve o config. O nome precisa ser só letras, números, `.`, `_` e `-`: outro nome é recusado antes de instalar qualquer coisa. Se o hub já tem um ambiente com esse nome, o script não troca o token dele (`cthubd add-env --no-replace`, que sai com 3) e não liga este ambiente: use outro `--env-name`. Um `hub_url` que já aponta para outro hub fica como está, com aviso. Se o `ctowerd` estava no ar e o config mudou, o script roda `ctower restart`, que recusa com sessões vivas (nesse caso, reinicie depois). Com `hub = true` no config do `ctowerd` (o hub antigo do #64), o script instala o `cthubd` mas não o sobe nem liga o ambiente, e não troca os binários do `ctowerd`: ele mostra os comandos da migração (seção 5). Depois do `cthubd migrate`, o config já não tem `hub = true` e já traz `hub_url` e `hub.token`, e o script volta a funcionar normalmente com `--hub --env`, sem gerar outro token. Na migração, porém, atualize o `ctowerd` com `ctower update` (seção 5, passo 6): o script troca os binários sem guardar os anteriores, e depois dele `ctower update --rollback` não serve para voltar atrás.

### Ambiente com hub remoto (`--env --hub-url`)

Para um ambiente (Linux ou macOS) cujo hub roda em outra máquina: no hub, `cthubd add-env <nome>` imprime o token de sync; no ambiente:

```bash
CT_HUB_TOKEN=<token> bash scripts/provision/provision.sh --env --env-name <nome> --hub-url http://<ip-do-hub>:7879
# ou: ... --hub-token-file arquivo   (use '-' para ler do stdin)
```

O `hub_url` é sempre `http://` direto na porta do hub (na LAN, com `bind` no IP da LAN ou `0.0.0.0`, ou no IP Tailscale): o `ctowerd` não fala HTTPS com o hub, então a URL do `tailscale serve` ou da Cloudflare não serve para o sync. Qual porta e qual token cada caso usa (sync dos ambientes × PWA): [`docs/acesso-remoto.md`](acesso-remoto.md), seção 7.

O token nunca vai como argumento. O script grava `hub.token` (0600) e `env_name`/`hub_url` no topo do `config.toml`. Rodar de novo não troca o token nem reescreve o config, e um `hub_url` que já aponta para outro hub fica como está, com aviso. `--hub-url` não vale junto de `--hub` (aí a ligação é ao hub local).

### macOS (Mac mini como hub)

O release não tem binário de hub para macOS, então o build é local (o CI de macOS está ligado desde o #253, `docs/ci.md`). Pré-requisitos: Xcode Command Line Tools (`xcode-select --install`), Node ≥ 20 (`brew install node`; o script instala com o Homebrew se faltar) e, para o token do GitHub do hub, o `gh` (`brew install gh`). O script instala o rustup se faltar.

```bash
bash scripts/provision/provision.sh --hub
```

No macOS valem `--hub` (hub) e `--env` (ambiente, `docs/ambiente-macos.md`). Para o ambiente ligar a um hub em outra máquina, veja "Ambiente com hub remoto" abaixo. O script compila o `cthubd` e instala o LaunchAgent `packaging/launchd/ai.deep-ion.cthubd.plist` em `~/Library/LaunchAgents/`, com o `@HOME@` trocado pelo seu HOME (o launchd não expande `~`). Depois carrega o agente com `launchctl bootstrap gui/$(id -u) ...`. O agente sobe no login e reinicia se o processo cair com erro. Log: `~/Library/Logs/ctower/cthubd.AAAA-MM-DD.log` (diário, com retenção; docs/ambiente.md, "Logs"). À mão:

```bash
(cd ui && npm ci && npm run build:web)
CTHUB_WEB_REQUIRED=1 cargo install --locked --path crates/cthubd
sed "s|@HOME@|$HOME|g" packaging/launchd/ai.deep-ion.cthubd.plist > ~/Library/LaunchAgents/ai.deep-ion.cthubd.plist
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/ai.deep-ion.cthubd.plist
launchctl kickstart -k gui/$(id -u)/ai.deep-ion.cthubd   # reiniciar
launchctl bootout gui/$(id -u)/ai.deep-ion.cthubd        # parar (antes de um cthubd restore)
```

O LaunchAgent é do usuário e só sobe depois do login. Para o hub voltar sozinho depois de um reboot, ligue o login automático desse usuário (ou mantenha a sessão aberta).

### Primeira subida

O serviço roda `cthubd serve` (o padrão sem subcomando). No primeiro boot ele gera `ui.token` (token de UI do hub, `0600`) e `hub_id` (identidade do hub nos eventos que ele mesmo grava). Também gera `secrets.key` (`0600`), a chave age do hub que abre o store de secrets e variáveis em `secrets.age` (`0600`, criado na primeira gravação). Configure a chave de recuperação na tela **Hub** (veja [Chave de recuperação](#chave-de-recuperação)): com ela, o `secrets.age` abre sem `secrets.key`, então não é preciso guardar a chave do hub à parte. A cada alteração, o hub copia o `secrets.age` (já cifrado) para `secrets_snapshot_dir` (veja [Snapshots de secrets](#snapshots-de-secrets)). Até a recuperação estar configurada, o store é cifrado só para o hub, o log avisa "recuperação não configurada" e a faixa de atenção mostra o aviso. `hub.status` lista os avisos do backup (snapshots desligados, `backup_dir` no mesmo disco do `hub.db`, último snapshot falho ou mais velho que 2 × `backup_interval_hours`, e os do envio remoto, veja [Backup remoto](#backup-remoto-disco-local-google-drive-backblaze-b2-e-s3)), os da chave de recuperação (`recovery_not_configured`, `recovery_reverify_due`), os dos snapshots de secrets (`secrets_snapshot_stale`, `secrets_snapshot_unreachable`, `secrets_snapshot_same_device`) e `secrets_rotate_pending` (secrets a trocar na origem depois de uma restauração com a chave de recuperação, veja [Restaurar e rotacionar as chaves](#restaurar-e-rotacionar-as-chaves-dos-secrets)).

### Ligar a UI ao hub

A UI tem uma conexão com o hub separada das conexões com os ambientes: em **Configurações → Hub**, informe a URL do hub (`http://<máquina>:7879`, a mesma do `hub_url` dos ambientes, ou `ws://<máquina>:7879/ws`) e o token de UI do hub (o conteúdo de `~/.config/cthub/ui.token` na máquina do hub). O token fica em `hub.json` no diretório de dados do app e nunca volta para a tela. A conexão confere o protocolo do hub pelo `hub.info` (major 1), à parte do protocolo dos ambientes (major 2).

Com a conexão, a tela **Hub** cadastra, edita e exclui projetos, atribui e remove atribuições (com o estado pendente, aplicada ou com erro), lista os ambientes ligados (`hub.envs.list`, com as limpezas pendentes que cada um informou no último envio: `cleanup = { checked_at, items, bytes }`, ou `null` se nunca informou, issue #287), mostra os avisos de `hub.status` (também na faixa **Precisa de você** da Sala de controle) e a quarentena, e edita as conexões. O token do GitHub do hub se troca em **Hub › Conexões**, na credencial da conexão `github` (#263): a seção **Token do GitHub** saiu da tela com os métodos `github.status|set_token|clear_token` do hub (#237). Quando o hub pede `confirm: true` (exclusão com atribuições, remoção com sessões vivas), a UI mostra a mensagem dele e pede a confirmação. Terminal, `attach`, sessões vivas e recuperação continuam em cada ambiente; para iniciar uma sessão, a tela Projeto escolhe um ambiente conectado onde o projeto está atribuído (os aplicados primeiro).

Com o hub fora do ar, a UI mostra "hub indisponível" e segue operando as sessões nos ambientes com a configuração em cache.

Numa máquina só, `scripts/provision/provision.sh --hub --env` instala o hub e o ambiente juntos e já os liga (token de sync e `hub_url = "http://127.0.0.1:7879"`; veja "Máquina única" acima).

O hub sincroniza com o GitHub todos os projetos cadastrados, com o token da conexão `github` (#275; veja "Conexões"). Sem conexão GitHub no hub, vale o `gh auth token`.

### Atualizar o hub: pela UI ou `cthubd update`

O hub se atualiza como o ambiente (`ctower update`, em [`ambiente.md`](ambiente.md#atualizar)): build local de um clone dedicado, no próprio binário `cthubd`, sem depender do `ctower`. **Atualize o hub antes dos ambientes**: quando o protocolo muda (ex.: hub 1.7 com ambiente 2.5), o ambiente novo espera um hub que já o entenda.

**Pela UI (#421):** em **Manutenção › Atualizações › Hub** do app desktop aparecem a versão, o commit e o protocolo no ar, a versão disponível no `update_ref` (com os commits novos) e os botões **Verificar agora**, **Atualizar o hub** e **Voltar à versão anterior**. O andamento aparece ao vivo (buscando, compilando, guardando, instalando, reiniciando, conferindo). Durante o restart a conexão com o hub cai; a UI reconecta sozinha e mostra o resultado (inclusive o rollback automático, com o fim do log). A tela também avisa se algum ambiente já está numa versão à frente do hub, e a confirmação de **Atualizar** em Ambientes alerta quando o hub tem atualização pendente. A faixa "Precisa de você" e a Visão geral da Manutenção mostram o hub atrás do `update_ref`. Na web (PWA) é só leitura: o estado aparece nos dados do hub, sem os botões.

- O hub verifica sozinho no boot e a cada `update_check_interval_hours` (padrão 6; `0` desliga). A verificação só busca o ref e compara; nunca instala.
- O atualizador roda fora do serviço, porque o restart o encerraria: no Linux, numa unidade transitória do systemd de usuário (`systemd-run --user --unit cthubd-update`, log em `journalctl --user -u cthubd-update`); no macOS, num processo com sessão própria (`setsid`), que o `launchctl kickstart -k` não leva junto. Os dois rodam o mesmo `cthubd update` do terminal, com o `PATH` do serviço: o Node, o npm e o `cargo` precisam estar nele (ou em `CTHUB_NODE`, `CTHUB_NPM` e `CTHUB_CARGO`).
- O andamento e o resultado ficam em `update/state.json`; o hub novo lê o arquivo no boot e segue acompanhando até a conferência final.
- **Voltar à versão anterior** só aparece com uma versão guardada. Se o `hub.db` vai voltar do snapshot, a UI mostra o que sai do banco em uso (como o `--force` do terminal) e pede uma segunda confirmação.
- Métodos do `/ws` (protocolo 1.6): `hub.update.get` (só lê), `hub.update.check`, `hub.update.start`, `hub.update.rollback { force }` (sem `force` e com o banco voltando, erro `-32025` com o que se perde) e o push `hub.update.status`. Na web, só `hub.update.get` e o push.
- Hub anterior ao 1.6: a UI não mostra os botões; atualize-o uma vez pelo terminal.

**No terminal** da máquina do hub:

```bash
cthubd update --check      # versão no ar × a do update_ref
cthubd update              # compila, guarda, instala, reinicia e confere
cthubd update --rollback   # volta para a versão anterior (com --force se o hub.db migrou)
```

```toml
# ~/.config/cthub/config.toml
update_repo = "https://github.com/deep-ion-ai/ctower-agents.git"
update_ref = "release"     # canal: a última release publicada (padrão), uma branch (ex.: "develop") ou uma tag (ex.: "v0.3.0")
update_check_interval_hours = 6   # verificação periódica (só confere); 0 desliga
```

- **Canal:** os mesmos valores do ambiente ([`ambiente.md`](ambiente.md#atualizar)). Com `release`, só uma release publicada vira atualização (#125); numa branch, a UI avisa que cada merge vira atualização. Quem tem `update_ref = "main"` escrito continua na `main`; para trocar, edite o arquivo e reinicie o `cthubd`.
- **Onde:** `~/.local/share/cthub/update/`: o clone em `src`, o build em `target`, o binário anterior em `prev/`, o snapshot em `db/`, o andamento em `state.json` e o log em `update.log`.
- **Node:** antes de tudo (antes do fetch, de qualquer backup e da troca do binário), confere `node --version` (≥ 20) e `npm --version`. Sem eles, falha com a mensagem do requisito e nada muda.
- **Build:** `npm ci` e `npm run build:web` em `src/ui` e `cargo install --locked` do `crates/cthubd` do commit do `update_ref`, com `CTHUB_WEB_REQUIRED=1`. Se falhar, nada muda.
- **Backup:** antes de instalar, guarda o binário atual e tira um snapshot consistente do `hub.db` com `VACUUM INTO`, com o serviço no ar e o WAL aberto (não é uma cópia crua do arquivo).
- **Saúde:** depois do restart (`systemctl --user restart cthubd` ou `launchctl kickstart -k`), espera até 60 s (`CTHUB_UPDATE_VERIFY_SECS`) o `/healthz` de um hub responder e o `hub.info` responder pelo `/ws` com o token de UI (`ui.token`), com o commit novo e um protocolo válido. A major do protocolo pode mudar entre versões.
- **Rollback automático:** se o hub novo não ficar saudável, o atualizador para o serviço e volta o binário anterior. Se o esquema do `hub.db` migrou (`user_version` maior), ele também:
  - guarda o banco em uso como `hub.db.pre-rollback-<AAAAMMDD-HHMM>` (cópia consistente com `VACUUM INTO`, que inclui o WAL; nunca sobrescreve uma cópia anterior);
  - volta o `hub.db` do snapshot;
  - sorteia outra `config_epoch`, para os ambientes receberem o conjunto completo no próximo pull.

  Depois, sobe o serviço de novo. O que o hub novo aceitou depois do snapshot (pushes, cadastros, tokens) fica só na cópia `pre-rollback`. O log (`update/update.log`) avisa disso. Rode `ctower hub resync` e `ctower hub sync` em cada ambiente para reenviar o que eles ainda não podaram.
- **Rollback manual:** `cthubd update --rollback` faz o mesmo. Se o `hub.db` vai voltar do snapshot, ele recusa sem `--force` e mostra o que sai do banco em uso: a data do snapshot, os esquemas e as linhas a mais por tabela (ex.: `event +120, env_token +1`). Com `--force`, segue como o automático (cópia `pre-rollback`, época nova e o aviso do resync).
- **Primeiro plano:** no terminal, o comando roda fora do cgroup do serviço, então o restart não o interrompe. Numa sessão SSH, rode dentro do `tmux`, porque uma queda da conexão no meio deixaria a atualização sem a conferência final. Reiniciar o hub não encerra sessões de agentes: elas rodam nos ambientes, que esperam no outbox enquanto o hub está fora.
- **Máquina única:** `ctower update` atualiza só o `ctowerd` e o `ctower`, e `cthubd update` atualiza só o `cthubd`. Rode os dois. Cada um tem o próprio clone e o próprio build.

## 2. Projetos e atribuições

Projetos nascem e são editados **só no hub** (UI do hub, métodos `hub.projects.*`). O ambiente não cria nem edita projetos.

- **Cadastrar:** `hub.projects.add { url, tracker?, forge?, name?, base_branch?, protected_branches? }`, pela URL do GitHub (`https://github.com/o/r`, `git@github.com:o/r.git`...), sem clone. O hub valida com o token da conexão GitHub do projeto que o repositório existe e que `base_branch` (padrão `develop`) existe. Protegidas padrão: `develop`, `main`, `master`. A conexão GitHub vai em `tracker: { kind: "github", connection }` e `forge: { kind: "github", connection }` (#275): a mesma nos dois; a dada num lado só vale para os dois, e duas diferentes são recusadas. Sem conexão (ou `connection: null`), vale a conexão `github` padrão. `hub.projects.update` troca a conexão com os mesmos campos.
- **Cadastrar Jira + GitLab (#348):** `hub.projects.add { tracker: { kind: "jira", connection, project_key, active_sprint_only?, jql?, max_issues?, epic_link_field?, epic_name_field?, sprint_field?, type_map? }, forge: { kind: "gitlab", connection, clone_url }, branch_pattern?, attribution?, name?, base_branch?, protected_branches? }`. O `owner/repo` vem do caminho do GitLab (`grupo/projeto/app` → `grupo/projeto` + `app`). O hub não alcança o Jira nem o GitLab e não usa o token do GitHub: confere a forma (combinação, campos e `branch_pattern`) e a conexão referenciada (existe, é do tipo do papel e passa na validação do descritor), e o ambiente de sync confere o resto no primeiro ciclo. Só as combinações GitHub + GitHub, Jira + GitLab e GitLab + GitLab são aceitas. A URL, o host e a credencial **não** ficam no cadastro do projeto: vêm da conexão referenciada em `connection` (veja "Conexões", abaixo), e o hub recusa projeto Jira ou GitLab sem ela (#277). O caminho do GitLab sai da URL de clone (`clone_url`, obrigatória); o repositório do projeto é o host da conexão e esse caminho, então trocar a conexão do GitLab por uma de outro host é recusado como troca de repositório. Sem `type_map`, o hub preenche o padrão (`Epic`/`Épico` → épico, `Bug`/`Erro` → bug). **O que sincronizar:** com `active_sprint_only: true` ("Sincronizar somente a sprint ativa", marcado por padrão no formulário de projeto novo), o JQL do sync é `sprint in openSprints()`, o `jql` do cadastro é ignorado e não há limite de quantidade (o campo de limite fica oculto e é ignorado no sync). Desmarcado, o `jql` é obrigatório e o `max_issues` (padrão 100, de 1 a 5000) limita o espelho às N issues mais recentes do JQL por `updated` (a listagem vai sem o `--reverse`, que no jira-cli 1.7.0 inverte a ordem padrão decrescente, e para em N chaves), além das que têm work item e dos pais delas; o hub recusa o cadastro sem JQL ou com limite fora da faixa. **Cadastro anterior** (sem os campos): `active_sprint_only = false` e `max_issues = 100`, então a próxima reconciliação poda o espelho para as 100 issues mais recentes do `jql` (ou do projeto, sem JQL), mantendo as com work item; editar o rastreador desse projeto pede o JQL (a edição só do nome, das branches ou do ambiente de sync não confere o filtro).
- **Cadastrar GitLab + GitLab (épico #460):** `hub.projects.add { tracker: { kind: "gitlab", path?, epic_label?, label_map?, labels?, milestone?, max_issues?, connection? }, forge: { kind: "gitlab", connection, clone_url }, branch_pattern?, attribution?, name?, base_branch?, protected_branches? }`. Na UI, escolha **GitLab** para o código e para as issues. Por exemplo, `clone_url: "https://gitlab.example.com/acme/acme-web.git"` cadastra `acme/acme-web`.
  - As issues são as do próprio repositório: a conexão e o caminho do rastreador são os da forja (herdados quando vazios; diferentes são recusados). Como no Jira, o hub não alcança o GitLab: confere a forma e a conexão, e o ambiente de sync confere o resto.
  - **Épicos:** o GitLab Free não tem Epics. Épico é a issue com a `epic_label` (padrão `epic`), e as sub-issues são os itens filhos dela na hierarquia de work items (tasks).
  - **Labels:** `label_map` dá a cada label o papel `bug` ou `chore` (prefixo da branch) ou `ignore` (fora do espelho); padrão `bug=bug`. A `epic_label` não pode ter papel.
  - **Filtro do sync:** `labels` (a issue precisa de todas), `milestone` (título) e `max_issues` (as mais recentes por `updated_at`; padrão 100, de 1 a 5000).
  - **Credencial:** o token da conexão precisa do escopo `api`, com que as sessões criam issues pelo glab.
  - **Não se aplica:** release, modo autônomo, caminhos sensíveis e troca de repositório são só de projetos GitHub. A execução de épico ainda não foi adaptada ao GitLab.
- **Prontidão do projeto GitLab:** o ambiente de sync confere o glab instalado, a credencial, a API e o escopo `api`, e manda o resultado no `tracker_status`. O que falta aparece em **Configurações do projeto › Repositório e rastreador › Ambiente de sync**, com a instrução de cada item, e na modal de início de sessão (pelo `env.info.trackers`, sem bloquear). Se o GitLab não informa os escopos do token, a prontidão mostra "escopos não conferidos" e não impede.
- **Ambiente de sync (Jira e GitLab):** a primeira atribuição de um projeto Jira ou GitLab sem ambiente de sync o elege (`hub.assignments.add` responde `sync_env: true`). Só ele envia o espelho (`issue_mirror`, `pr_mirror`, `tracker_status`); o de outro ambiente é descartado com ack e aviso no log. `hub.projects.update { owner, repo, sync_env }` troca, entre os atribuídos. Remover a atribuição dele deixa o projeto sem ambiente de sync, e a saúde avisa (`rastreador_sem_sync`). O sync do GitHub do hub pula projetos Jira e GitLab.
- **Ciclo do sync do GitLab (no ambiente de sync, a cada `jira_sync_interval_secs`):** reconciliação no primeiro ciclo, a cada 24 h e com a configuração mudada (abertas e fechadas do filtro, com poda); no resto, incremental por `updated_after`. Cada issue nova ou alterada tem a hierarquia lida (4 em paralelo). A poda, as issues fixadas por terem work item (`gitlab:pinned`), a retentativa (`gitlab:retry`) e as travas são as do Jira. Os MRs, o pipeline e as discussões seguem como na forja GitLab (veja [`ambiente.md`](ambiente.md), "GitLab").
- **Ciclo do sync do Jira (no ambiente de sync, a cada `jira_sync_interval_secs`):** o jira-cli 1.7.0 `issue list --raw` não traz o status nem o épico, então o ciclo lista as chaves do recorte e lê com `issue view --raw` cada issue nova ou com `updated` diferente do cache (4 em paralelo). O recorte é incremental (`updated >= -<m>m` desde o último sucesso), com reconciliação diária e no primeiro ciclo (abertas e fechadas nos últimos 30 dias); o `jql` do cadastro entra nos dois e limita o que é sincronizado — num projeto grande, use-o para encurtar o primeiro sync (ex.: `statusCategory != Done OR updated >= -365d`). As issues lidas são gravadas em lotes de 200 e sobem ao hub em seguida (`issue_mirror`), com o progresso no log do ctowerd (`jira: <owner>/<repo> N de M issues lidas`) e no `tracker_status` (`readiness.progress = { done, total, started_at }`, no máximo a cada 30 s, mostrado na prontidão como "Sincronizando… N de M"; ausente fora do ciclo e nos ambientes anteriores). O cursor incremental e a marca da reconciliação só avançam quando o ciclo termina: um ciclo interrompido deixa os lotes gravados e o próximo recomeça do mesmo recorte, pulando o que já está no cache. A falha de leitura de uma issue não derruba o ciclo: ele termina com aviso no `last_error` (`N issue(s) não lidas, a ler de novo no próximo ciclo: PROJ-1, ...`) e as chaves são lidas de novo no ciclo seguinte. Senha recusada, jira-cli ausente, configuração ausente ou 10 leituras seguidas falhando (Jira fora do ar) derrubam o ciclo. A listagem (`issue list`, 100 chaves por página) tem prazo próprio por página, `jira_list_timeout_secs` (padrão 120 s; num Jira lento cada página leva 10–20 s), separado do `jira_view_timeout_secs` (padrão 30 s) do `issue view` e das conferências; a página que estoura o prazo ou falha por erro transitório é pedida de novo até 2 vezes (esperas de 2 s e 5 s, log `jira: <owner>/<repo> página <offset> da listagem falhou (<erro>), tentando de novo (n/2)`), e só a terceira falha seguida derruba o ciclo (senha recusada e configuração ausente não são tentadas de novo). Vale para as três listagens: incremental, reconciliação e a do JQL da poda. Durante a listagem, o log mostra `jira: <owner>/<repo> listando… N chaves` a cada 5 páginas e o `readiness.progress` vem com `total = 0` e `done` = chaves listadas (na prontidão: "Sincronizando… listando as issues, N até agora").
- **JQL e poda do espelho:** o filtro (o JQL efetivo, o modo sprint ativa e o limite) define o conjunto espelhado. Mudar qualquer um força uma reconciliação, mas não relê o que já está no cache com o mesmo `updated` (só mudar o mapa de tipos, os campos do épico ou da sprint, a URL ou a chave relê tudo). Em toda reconciliação (a diária, a da mudança do filtro), depois das leituras, o ambiente de sync lista o JQL efetivo puro (com o limite) e tira do espelho as issues que não vêm mais nele, no ambiente e no hub (`issue_mirror` com `removed: true`; o hub anterior ignora o campo e só regrava a issue), com o log `jira: <owner>/<repo> N issue(s) fora do JQL removidas do espelho (M mantidas por ter work item)`. **Exceção:** a issue com work item (de qualquer status, inclusive concluído) e os ancestrais dela (o épico de uma sub-issue com work item) ficam no espelho e continuam atualizados: as chaves vão para `jira:pinned:<owner>/<repo>` no `gh_etag` e são lidas pela chave em todo ciclo, como as que falharam. O hub também não apaga a issue que tem work item no hub (de qualquer ambiente). **Proteções:** sem poda se a listagem do JQL falhar ou vier vazia, nem, com o filtro igual ao do último ciclo, se ela tiraria mais da metade do espelho (provável listagem incompleta; fica o aviso no log). Com o filtro mudado (inclusive a primeira reconciliação de um cadastro anterior ao modo e ao limite), a poda grande é esperada e passa. Entre as reconciliações, o incremental só acrescenta: o espelho pode passar do limite até a reconciliação seguinte.
- **Sprints (Jira Software):** cada issue do espelho guarda as sprints em que está ou esteve (`sprints`: `{ id, name, state: active|closed|future, board_id, start_date, end_date, complete_date }`, datas em ms), da mais antiga para a mais recente, no `issue_cache` do ambiente e do hub e no `issue_mirror` (campo opcional: hub e ambiente anteriores ignoram ou mandam sem ele, e a issue fica sem sprint). O campo vem de `sprint_field` no cadastro (ex.: `customfield_10600`); vazio = **autodetecção** em cada `issue view --raw`: o primeiro `customfield_*` cujo valor é uma lista de textos `com.atlassian.greenhopper.service.sprint.Sprint@...[id=...,state=...,name=...]` (Jira Server/Data Center, como o 8.5.2 do exemplo, inclusive com o `&lt;null&gt;` escapado) ou de objetos com `id`, `name`, `state` e `boardId`/`rapidViewId` (Jira Cloud e versões novas). O nome pode ter vírgula e `=`: o texto é cortado pelas chaves conhecidas. Mudar o `sprint_field` relê o projeto na reconciliação seguinte; a primeira versão com sprints relê o projeto uma vez sozinha (a marca da reconciliação leva a versão do espelho), para preencher as issues já espelhadas.
- **Filtro por sprint (UI):** na tela Projeto (árvore do painel lateral e Quadro, local e do hub), os projetos Jira ganham o seletor **Sprint**: Todas, Sprint ativa (as issues com uma sprint `active`), cada sprint conhecida do projeto (derivada das issues, da mais recente para a mais antiga, com estado e datas: `Sprint 48 · ativa · 26/10–06/11`) e Sem sprint. Uma issue pertence a uma sprint se ela está na lista dela. Com uma sprint escolhida (ou a ativa), os concluídos dela aparecem também. A escolha fica guardada por projeto no `localStorage` (`ct.project.sprint`); a sprint que sumiu do espelho volta a "Todas". Cada item mostra a sprint atual (a ativa, ou a última) num chip discreto. Sem nenhuma issue com sprint no espelho (o sync ainda não as leu, ou o projeto não usa sprints), o filtro mostra o aviso discreto "sprints ainda não lidas (aguarde o próximo sync)"; com "Sprint ativa" escolhida e nada nela, a árvore diz "Nenhum item na sprint ativa" (com o mesmo aviso, se for o caso) no lugar da mensagem genérica de filtro. Projetos GitHub não têm o seletor.
- **Editar:** `hub.projects.update { owner, repo, name?, base_branch?, protected_branches?, tracker?, forge?, branch_pattern?, attribution?, sync_env?, docs?, session_templates?, autonomy?, wip_limits?, approval?, release?, sensitive_paths? }` (a branch nova é validada no GitHub, só em projeto GitHub; o tipo do rastreador e da forja e o repositório do GitLab não mudam; `branch_pattern: ""` volta ao padrão do rastreador).
- **Trocar o repositório (#423):** `hub.projects.rename { owner, repo, new_owner, new_repo }`, em **Configurações do projeto › Geral › Trocar repositório** (hub 1.36, só no app desktop), para quando o repositório foi renomeado ou transferido no GitHub. Renomeie lá antes. Só projetos GitHub + GitHub.
  - **Conferência:** com o token da conexão do projeto, o nome do cadastro tem de redirecionar para o mesmo `id` do repositório novo. O hub recusa, sem mudar nada, se for outro repositório, se o destino já estiver cadastrado, se houver sessão viva (a de release conta) ou execução de épico em andamento (a mensagem lista quais), se a pasta de docs de destino tiver arquivos ou se o escopo de destino já tiver um secret com o mesmo nome. Destino com lápide é aceito: ela não tem histórico.
  - **O que vai junto:** a linha do projeto mantém o `id`, e com ele work items, sessões, decisões, eventos, atribuições, regras e configurações. Os secrets e variáveis do projeto passam ao escopo novo, a pasta `<docs_dir>/<owner>__<repo>` é renomeada, e a quarentena que houver com o nome novo é reaplicada. O nome de exibição não muda. Sem `docs_dir` no hub, a pasta de `docs_root` é renomeada à mão (a resposta avisa em `docs_note`).
  - **Ambientes:** o `GET /sync/config` manda os nomes anteriores em `previous`. O ambiente leva a linha local, o outbox pendente e os arquivos compartilhados para o nome novo, mantém a pasta do clone (mesmo com o caminho padrão `<repos_root>/<repo>`) e troca o `origin`, que vale também para os worktrees. O ambiente desligado se ajusta no primeiro pull.
  - **Nome anterior:** fica como apelido (`project_alias`), e o que um ambiente enviar com ele entra no projeto certo. Outro projeto só pode usar esse nome depois que todos os ambientes atribuídos relatarem a troca.
  - **Versões:** o contrato de sync passou a 1.1, então um ambiente anterior é recusado (`426`) até ser atualizado e nunca recebe uma troca que não entende.
  - **Aviso:** quando o sync do hub percebe que o repositório mudou, o `hub.status` traz o aviso `repo_moved` e o nome novo em `moved`, e a UI oferece a troca. Até lá, as leituras seguem o redirecionamento com o token; uma escrita redirecionada (merge da release, exclusão de branch) falha com "o repositório mudou de nome ou de dono".
- **Excluir:** `hub.projects.delete { owner, repo, confirm? }`. A exclusão **apaga o histórico do projeto no hub** (work items, sessões, decisões, eventos, espelho do GitHub), que é a única cópia. Com atribuições ativas ou sessões vivas relatadas por algum ambiente, o hub recusa sem `confirm: true` e lista os ambientes e as sessões. As atribuições ficam removidas e o relato dos ambientes (`project_location`) é apagado com o histórico. Antes de apagar, tira um snapshot fora da rotação em `backup_dir` (`hub-<AAAAMMDD-HHMM>-pre-delete.db`); para desfazer, `cthubd restore` desse arquivo. O projeto fica como **lápide**: o que um ambiente ainda enviar dele é descartado. Cadastrar de novo o mesmo `owner/repo` limpa a lápide. Para mostrar o que seria atingido antes de pedir a confirmação, `hub.projects.impact { owner, repo }` devolve as mesmas atribuições ativas e sessões vivas que a recusa lista.

- **Rótulo de aprovação (#124):** `hub.projects.add|update { approval: { label, required } }`, em **Configurações do projeto › Aprovação** (hub 1.18 e ambiente 2.18). `label` é o rótulo (label do GitHub ou do Jira) que aprova a issue, padrão `aprovada`; vazio desliga. `required` ("Exigir para iniciar sessão", padrão desligado) faz o **ambiente** recusar o `session.start` de uma issue sem o rótulo, com o erro `APPROVAL_REQUIRED` (-32052) e a mensagem `aguardando aprovação: <item> não tem o rótulo "<rótulo>"...`. O objeto inteiro substitui o anterior (campo ausente = padrão); o rótulo sai sem espaços nas pontas, tem até 100 caracteres e uma linha. Mudar incrementa o `config_rev` e chega aos ambientes pelo pull. A comparação não diferencia maiúsculas. O item conta pelos próprios rótulos: o épico pelo dele, a sub-issue pelo dela (não herda do épico; a sessão do épico também não começa a sub-issue sem o rótulo, em `ledger_start_sub_issue`). Sessão de planejamento (sem issue) e sessão do gestor não passam pela regra. Na UI, a árvore e a tela da issue mostram o selo **aguardando aprovação** nas issues abertas sem o rótulo (só com a exigência ligada), e a modal de início avisa e oferece **Iniciar mesmo assim**, que pede confirmação e manda `override_approval: true`; o ambiente então inicia e grava uma decisão `orientada` no work item. O gestor e as automações (o agendador do piloto automático, #183) nunca mandam `override_approval`. Para o agendador, `Hub::approval_status(owner, repo, number)` (e o atalho `Hub::is_approved`) diz, pelo espelho do hub, se o item está aprovado, sem iniciar sessão; a fila confere o rótulo mesmo com a exigência desligada, e item fora do espelho não está aprovado. Também vale para a sessão autônoma (`autonomous: true`): a recusa vem antes de alinhar a branch de integração. Hub anterior à 1.18 não mostra a seção; ambiente anterior à 2.18 ignora o campo e não recusa.

- **Docs do projeto (#440):** `hub.projects.add|update { docs: { enabled, project_dirs, epic_dirs } }` (veja [Docs dos projetos](#docs-dos-projetos-fora-do-repositório)). O objeto inteiro substitui o anterior; campo ausente = padrão (`enabled: false`, listas vazias). As pastas são caminhos relativos (`analises`, `specs/telas`), sem `..`, `.`, pasta oculta nem raiz; o hub apara, tira barras das pontas e repetidos, e recusa o resto. Mudar o modelo incrementa o `config_rev`.

Cada mudança em projeto ou atribuição incrementa o `config_rev` do hub (`hub.info`) e grava o valor no `rev` da linha. É a base do pull da configuração pelos ambientes.

### Conexões

Uma **conexão** é um serviço externo cadastrado uma vez no hub: GitHub, GitLab ou Jira. Os projetos a referenciam pelo `id` (`tracker.connection` no Jira, `forge.connection` no GitLab, os dois no GitHub, #275, e no GitLab + GitLab) em vez de repetir URL e credencial. O projeto GitHub sem conexão usa a conexão `github` padrão. A tela é **Hub › Conexões** (app desktop, `ui/src/hub/ConnectionsPanel.tsx`), e os métodos são `hub.connections.list|add|update|delete|test` (#235, #238).

- **Campos:** `name` (único; minúsculas, dígitos, `-`, `_` ou `.`; até 64 caracteres; ex.: `jira-empresa`), `kind` (`github`, `gitlab` ou `jira`), `endpoint` (URL do Jira, host do GitLab ou API do GitHub; vazio = a padrão do tipo), `credential` e `options` (específicos do tipo, como o `config_file` do Jira). O tipo não muda depois do cadastro, porque os projetos dependem dele.
- **Fonte da credencial** (`CredentialSource`, em `crates/ct-core/src/provider.rs`): `secret` (nome de um secret do hub), `command` (comando cuja primeira linha é o token), `cli` (`gh auth token`), `file` (caminho de arquivo) e `none`. Cada tipo aceita só as formas que o descritor permite: Jira e GitLab, `command`, `secret` ou `file` (#274); GitHub, todas. O `cli` é o token da CLI do próprio tipo e só existe no GitHub.
  - `secret`: o ambiente lê o valor do cache de secrets dele (`secrets-cache.age`), pelas regras de sempre, no projeto em uso: a entrada do projeto (`owner/repo`) sobrepõe a global. Para uma conexão que vários projetos usam, grave o secret como **global**; um secret de projeto com o mesmo nome vale só para aquele projeto. Na sessão, o prefixo do `jira`/`glab` leva `$(ctower secret get NOME)`, que lê o valor atual no projeto da sessão (o gestor vê só os globais).
  - `file`: caminho de um arquivo **na máquina que lê o token** (o ambiente; no `ct-gh` do hub, a máquina do hub); `~` e `~/...` são a pasta pessoal. O token é a primeira linha não vazia, sem espaços nas pontas, no sync e no prefixo da sessão (que lê o arquivo com `awk`).
- **Teste:** `hub.connections.test` confere o cadastro, sem rede, e, com credencial `secret`, se o secret existe no store do hub para cada projeto que usa a conexão (o do projeto ou o global; sem projeto, o global). Senão, a prontidão vem "a configurar" com o nome do secret e os projetos sem ele (#281). A identidade na rede ("quem sou eu") fica com o ambiente, que tem a credencial.
- **Exclusão e nome:** `hub.connections.delete` recusa uma conexão que algum projeto referencia. `hub.connections.update` também recusa trocar o nome de uma conexão em uso (#271): as sobrescritas `[connections."nome"]` dos ambientes são indexadas pelo nome e deixariam de valer. A tela mostra os projetos que usam cada conexão e deixa o campo de nome travado enquanto houver algum; para trocar o nome, crie uma conexão nova e troque a conexão dos projetos. Editar ou apagar uma conexão em uso sobe o `config_rev`, e os ambientes recebem a mudança no pull.
- **Entrega:** `GET /sync/config` leva ao ambiente as conexões referenciadas pelos projetos atribuídos a ele (`connections`) e os nomes de todas as conexões do hub, sem endereço nem credencial (`connection_names`, #270). Criar, renomear ou apagar uma conexão sobe o `config_rev`, para a lista de nomes chegar aos ambientes. O ambiente guarda as conexões no cache (`hub_connection_cache`) e as usa direto (#277): a URL do Jira, o host do GitLab, o `config_file` do jira-cli e o prefixo da sessão saem da conexão, com a sobrescrita do ambiente (`SharedCredentials::resolve`). O prefixo leva o comando que imprime o token (o da conexão, `ctower secret get NOME` ou a leitura do arquivo); o token do sync, da leitura de issue e do glab vem da fonte da conexão em si (#274). O cadastro do projeto no cache só referencia a conexão.
- **Na UI:** as respostas com projeto (`projects.list` e `dashboard.get` no ambiente; `hub.projects.list`, `hub.tree.get` e `hub.dashboard.get` no hub) levam `endpoints` (`jira_url`, `gitlab_host`, `jira_cli`, `glab_cli`), derivado das conexões por quem responde e fora do cadastro. Os links de issue e de MR e as variáveis `{{jira_url}}`, `{{jira}}` e `{{glab}}` dos templates saem daí: a UI não repete a regra do prefixo nem cruza o projeto com `hub.connections.list`. O do ambiente já vem com as sobrescritas dele; o do hub, com a fonte da conexão.
- **Sobrescrita no ambiente:** `[connections."nome"] credential_cmd` no `config.toml` do ambiente troca a fonte da conexão (comando, secret ou arquivo) por esse comando naquele ambiente, e é lido no boot e a cada pull. Só comando: um arquivo em outro caminho vira `cat`, `pass` etc., e o secret é do hub, igual em todos os ambientes. O ambiente avisa no log a sobrescrita cujo nome não existe no hub ("não casa com nenhuma conexão do hub"); a de uma conexão que existe, mas sem projeto atribuído ao ambiente, fica guardada sem aviso (#270). A tela é Configurações › Ambiente › Credenciais das conexões, no app desktop (`env.connections.get|set`, #276): lista as conexões que o ambiente conhece com a fonte do hub sem valor, grava no `config.toml` no lugar e vale no próximo uso, sem reiniciar. O antigo `[credentials."owner/repo"]` por projeto não tem mais tela; quando o hub manda conexões, o pull converte essas entradas em `[connections."nome"]` (#237), e o que não converte continua valendo.
- **Migração dos cadastros antigos (#237):** na subida do `cthubd serve`, os projetos com `url`/`credential_cmd` (Jira) ou `host`/`credential_cmd` (GitLab) viram conexões: os que têm o mesmo endereço, comando (e `config_file`, no Jira) dividem uma conexão, com nome derivado do tipo e do host (ex.: `jira-jira.example.com`). Os campos antigos saem do cadastro e o `connection` entra no lugar. Antes de gravar, o `hub.db` é copiado para `hub-<AAAAMMDD-HHMM>-pre-connections.db` no diretório de backup. A migração é idempotente: sem projeto antigo convertível, nada muda. Projeto sem URL ou host, ou sem comando, não migra e vira aviso. Junto, o `cthubd serve` cria a conexão padrão `github` (se ainda não existe), com `gh_api_url` e `Cli` ou `File` (se `github.token` existe).
- **No hub:** o hub não resolve token de Jira nem de GitLab: não fala com eles (o teste da conexão é sem rede) e só monta prefixos de sessão (o `issue_view` do gestor, os `endpoints` das telas) com o comando da fonte da conexão (`Hub::project_connections`), sem as sobrescritas dos ambientes.
- **Token do GitHub (#275):** o `ct-gh` (sync, validação do repositório e das branches, release, leitura de issue), no hub e no ambiente, pede o token ao resolvedor de credencial com a fonte da conexão GitHub do projeto (`ct_core::github_connection`) ou, sem ela, da conexão `github` padrão (a de nome `github`, que a migração cria). O hub confere que a conexão referenciada é do tipo GitHub. No hub, o `secret` vem do store do hub no escopo do projeto (o do projeto sobrepõe o global), o `file` é um caminho da máquina do hub e o `cli` é o `gh auth token` do `gh_bin`. O token fica em cache por projeto e sai no `401`; trocar a fonte da conexão vale no próximo uso. A conexão padrão conta como em uso pelos projetos GitHub sem conexão: editá-la sobe o `config_rev`, e ela vai no pull dos ambientes desses projetos. Na UI, o projeto GitHub escolhe a conexão em **Configurações do projeto › Geral** ("Conexão do GitHub"; vazio = a padrão), e o token se troca editando a credencial da conexão em **Hub › Conexões** (#263). No ambiente, vale a sobrescrita `[connections."github"]`, e o token resolvido entra no mascaramento das sessões do projeto. O caminho `file` é da máquina do ambiente: com a conexão `file` apontando para um arquivo que só existe no hub, o sync do ambiente falha com um erro que pede a sobrescrita da conexão ali (ex.: `gh auth token`), sem cair no `gh` local. O `~/.config/ctower/github.token` que a antiga tela do ambiente gravava vira, no boot e no pull, a sobrescrita das conexões GitHub em uso (#276; veja [`ambiente.md`](ambiente.md), "Credencial por ambiente").

### Limite de trabalho em andamento

Hub 1.17 (#126, épico #178). Cada projeto pode limitar o trabalho em andamento em **Configurações do projeto › Geral › Trabalho em andamento** (no app desktop; a web só mostra):

- **Limites:** `hub.projects.update { owner, repo, wip_limits: { max_sessions, max_prs } }`, o objeto inteiro substitui o anterior. `max_sessions` é o máximo de sessões de implementação simultâneas e `max_prs` o de PRs abertos por work items do projeto; nulo (ou campo vazio na UI) = sem limite, e cada um aceita de 1 a 1000. Fica em `HubProject.wip_limits` (`{}` = sem limite) e não vai aos ambientes.
- **Contagem:** `HubProjectView.wip = { sessions, prs, limits }` em `hub.projects.list`. `sessions` conta as sessões vivas (`starting`, `running`, `idle`) em issues e épicos do projeto, de **todos** os ambientes, como o hub as conhece pelo push; a sessão do projeto (planejamento, `#0`) não conta. `prs` conta os PRs abertos do espelho (`pr_cache`) ligados a work items do projeto. O limite está atingido quando o uso chega ao máximo (`N >= M`).
- **Cartão do projeto:** o índice de Projetos mostra "N de M sessões · N de M PRs abertos" de cada limite configurado e, no limite, o selo "limite de trabalho em andamento" (o motivo no `title`).
- **Início manual:** no limite, a modal de início de sessão de issue ou épico mostra o motivo e pede confirmação ("Iniciar mesmo assim"). Nada é recusado: o app desktop fala direto com o ambiente.
- **Início automático:** `session.start` com `autonomous: true` pelo canal do hub (`hub.env.call`, e o agendador #183) num projeto no limite é recusado pelo hub antes de chegar ao ambiente, com o erro estável `-32051` (`cthubd::wip::WIP_LIMIT_REACHED`) e a mensagem `owner/repo: limite de trabalho em andamento (N de M sessões); o início automático espera uma vaga`. Sem `owner` e `repo` nos parâmetros, o hub não sabe o projeto e recusa com o mesmo código.
- **Gestor:** cada projeto de `portfolio_overview` traz `wip` e, no limite, `wip_limit_reached` com o motivo; os limites fixos do gestor o instruem a não recomendar trabalho novo nem propor prioridade para isso nesse projeto e a mostrar "limite de trabalho em andamento".
- **Para o agendador (#183):** `ct_ledger::Hub::wip_usage(owner, repo)` (ou `project_wip(project_id)`) devolve o `ct_core::WipUsage`; `has_room()` diz se cabe mais uma sessão e `reason()` dá o motivo. A recusa do canal é `cthubd::wip::start_refusal(hub, method, params)`.
- **Versões:** os campos são opcionais. Hub anterior à 1.17 não manda `wip_limits` nem `wip`: a UI mostra só o aviso na seção e trata como sem limite. Ambiente de qualquer versão segue igual (o limite vive só no hub).

### Caminhos sensíveis

Hub 1.37 (#127, épico #135). O PR de um work item que altera um caminho sensível do projeto ganha um aviso na revisão. Só em projetos GitHub + GitHub.

- **Lista:** em **Configurações do projeto › Geral › Caminhos sensíveis** (no app desktop; a web só mostra), ou `hub.projects.update { owner, repo, sensitive_paths: [...] }`, a lista inteira substitui a anterior. Cada entrada é um arquivo ou uma pasta a partir da raiz do repositório, sem curinga, até 100. Vazia = desligado. Sem configuração, o repositório do Control Tower usa a lista padrão (workflows, varredura de segredos, provisionamento, atualizadores, guarda-corpo e release) e os outros ficam desligados.
- **Leitura:** o sync do hub lê `GET /pulls/{n}/files` (com ETag) só dos PRs abertos, ou encerrados há menos de um dia, cujo `updated_at` mudou. Projeto sem lista não faz essa chamada. O arquivo renomeado conta pelos dois nomes. A lista nova vale na hora para os PRs já lidos.
- **Aviso:** `hub.prs.sensitive` (também na web) devolve os `SensitivePr` dos projetos com lista, com os encerrados nos últimos 30 dias. O cartão Revisões, a tela da issue e a Revisão (desktop e web) mostram "Este PR altera: …", recolhido. Marcar como revisado só libera depois de abrir a lista, e de novo a cada push. As listas abertas ficam na memória da UI.
- **Limites:** a trava é da UI: o ambiente não conhece a lista, e o `review.mark_reviewed` direto não é recusado. Nada impede o merge. Com o hub fora do ar, ou enquanto o sync não leu os arquivos (a UI avisa), a marcação não é travada. Acima de 3000 arquivos, o GitHub corta a lista, e o aviso aparece mesmo sem caminho encontrado.

### Quarentena de push

O hub nunca cria projeto a partir do que um ambiente envia. O que chega de um projeto que não está cadastrado (e não tem lápide) recebe ack, para não travar o outbox do ambiente, e fica em **quarentena** no `hub.db`, com aviso no log e em `hub.status` (contagem por projeto e por ambiente). Ao cadastrar o projeto, a quarentena dele é reaplicada na ordem em que chegou. `hub.quarantine.list` mostra o que está em quarentena; `hub.quarantine.discard { owner, repo, confirm: true }` descarta.

### Atribuições

Para um ambiente executar um projeto, atribua o projeto a ele. O ambiente recebe a atribuição no próximo pull, clona ou valida o clone e relata o resultado.

- **Atribuir:** `hub.assignments.add { owner, repo, env, repo_path? }`. `env` é o `env_id` ou o nome do ambiente (que precisa ter se ligado ao hub uma vez; com nome repetido, use o `env_id`). `repo_path` vazio = padrão do ambiente (`<repos_root>/<repo>`, `~/projetos/<repo>`); senão, absoluto (`/`, `~` ou `C:\`). Repetir a mesma atribuição não muda nada; mudar o `repo_path` ou reatribuir uma removida gera `rev` novo.
- **Listar:** `hub.assignments.list { env?, owner?, repo? }` (só as ativas). `hub.projects.list` traz as atribuições de cada projeto em `assignments`; `locations` segue com o que os ambientes relataram.
- **Remover:** `hub.assignments.remove { owner, repo, env, confirm? }`. Com sessões vivas relatadas pelo ambiente nesse projeto, o hub avisa e exige `confirm: true`. A linha fica com `removed_at`, para o pull propagar a remoção.

Estado de cada atribuição (campo `state`), cruzando a atribuição (`rev`) com o relato do ambiente (`project_location`):

| Estado | Quando |
|---|---|
| `pending` (pendente) | sem relato com `applied_rev` (ambiente anterior à #177) ou `applied_rev` menor que o `rev` da atribuição |
| `applied` (aplicada) | relato `ok` com `applied_rev >= rev` |
| `error` (com erro) | relato `error` com `applied_rev >= rev`; a mensagem vem em `error` |

O relato chega pela fotografia do projeto no outbox (`/sync/push`), com os campos opcionais `state` (`ok`/`error`), `error` e `applied_rev`. O ambiente (#177) manda os três em toda fotografia do projeto, inclusive nas de erro e nas do `ctower hub resync`. Uma fotografia **sem** `applied_rev` (ambiente anterior à #177) atualiza só o caminho: o relato anterior fica como está, e uma atribuição aplicada não volta para pendente. Ambientes que não os enviam continuam sendo ingeridos normalmente.

O `applied_rev` relatado é o `rev` que o ambiente recebeu no pull para o projeto, o maior entre o da atribuição e o do projeto. Assim, depois de mudar a `base_branch` no hub, `applied_rev` mostra se o ambiente já recebeu a mudança.

Remover a atribuição tira o projeto da lista do ambiente, mas não apaga o clone nem os worktrees, nem encerra sessões.

### Docs dos projetos (fora do repositório)

Os docs de um projeto (análises, especificações, prompts, evidências) não vão para o repositório (épico #445). Ficam numa **única pasta na máquina do `cthubd`** (`docs_dir` no `config.toml` do hub; vazio = desligada; `hub.info.docs_dir`); os outros ambientes a acessam por um compartilhamento de rede montado. Não há sincronização, e o CT não monta nada.

```toml
# ~/.config/ctower/config.toml (de cada ambiente)
docs_root = "/srv/ct-docs"    # na máquina do hub: o mesmo docs_dir; nas outras: a montagem. Vazio = sem docs aqui
```

```text
<docs_root>/<owner>__<repo>/      # no GitLab, as barras do grupo também viram __
  _projeto/<project_dirs>
  epicos/<n>-<slug>/              # slug igual ao da branch do épico (slugify do título, 40)
    README.md                     # gerado uma vez: título, link da issue e sub-issues
    <epic_dirs>
```

- **Modelo:** `docs` do projeto no hub (`enabled`, `project_dirs`, `epic_dirs`), entregue pelo `GET /sync/config` em cada projeto. Hub anterior (sem o campo) = desligado.
- **Quando nasce:** `_projeto/` ao aplicar a atribuição (inclusive depois de uma mudança no modelo, que muda o `rev`) e em toda sessão do projeto; `epicos/<n>-<slug>/` na primeira sessão do épico **ou de uma sub-issue** dele (a pasta do épico pai). O título e as sub-issues vêm do espelho do ambiente.
- **Nunca sobrescreve:** só cria as pastas que faltam; o `README.md` só é escrito se não existe. Título do épico mudou: a pasta existente (`<n>` ou `<n>-*`) é reaproveitada, sem renomear.
- **Marcador `.ct-docs-root`:** ao subir com `docs_dir` configurado e existente, o `cthubd` cria o arquivo `.ct-docs-root` na raiz de `docs_dir` se faltar (nunca o sobrescreve e nunca cria `docs_dir`). O ambiente só considera `docs_root` acessível se ele for pasta **e** tiver o marcador: com a montagem cifs/fstab caída, o ponto de montagem continua ali como pasta local vazia, e sem o marcador o CT não cria a estrutura no disco local. Um `docs_root` apontado à mão para uma pasta que não é o `docs_dir` de um `cthubd` precisa do marcador (`touch <docs_root>/.ct-docs-root`); não apague o arquivo da pasta real.
- **Inacessível:** `docs_root` que não existe, não tem o marcador, não abre ou não responde em 2 s (montagem Samba/CIFS caída ou travada) não cria nada; registra aviso no log e a sessão sobe assim mesmo. `env.info.docs = { root, reachable, warning? }` mostra o estado (`warning: "docs_unreachable"`), e a UI mostra o selo "docs inacessíveis" no ambiente. O teste de acesso roda numa thread à parte: enquanto um teste anterior está preso, os seguintes respondem "inacessível" na hora.
- **Nas sessões (#441):** a sessão de issue, de épico ou de planejamento de um projeto com docs recebe `CT_DOCS_DIR=<docs_root>/<owner>__<repo>` e, se há épico (o próprio ou o pai da sub-issue), `CT_EPIC_DOCS_DIR=<pasta do épico>`; o Claude recebe `--add-dir <CT_DOCS_DIR>` e uma linha no system prompt: artefatos de análise, especificação, prompts e evidências vão em `$CT_EPIC_DOCS_DIR` (sem épico, `$CT_DOCS_DIR/_projeto`), nunca no repositório. A retomada recalcula tudo. Com `docs_root` inacessível, a sessão sobe **sem** as variáveis e o `--add-dir` (para o agente não gravar numa pasta local vazia no lugar da montagem), com o alerta `docs_unreachable` na UI e o evento `docs_unreachable` no log do work item. O gestor não recebe nada disso.
- **Na UI (#444):** em Hub › Projetos › Editar, "Pasta de docs do projeto" liga e desliga e as pastas do modelo vão uma por linha (o hub recebe o `docs` inteiro; hub anterior à 1.8 não mostra os campos). Na tela Projeto, **Abrir pasta de docs** (cabeçalho) e **Abrir pasta de docs do épico** (menu de contexto do épico) pedem ao ambiente `docs.dir { project_id, epic? }`, que cria o que faltar como a sessão faria (reaproveitando a `<n>-*` do épico) e devolve `{ path }`; o app desktop abre a pasta no gerenciador de arquivos (no Windows, `\\wsl.localhost\<distro>\...`). Só ambiente desta máquina, 2.8 ou maior: WSL, ou um "remoto" com URL de loopback (`localhost`, `127.0.0.0/8`, `::1`), como o `ctowerd` local do macOS, que abre o caminho direto (ex.: `/Volumes/ctdocs/...`); o botão fica desabilitado, com a dica do motivo, com docs desligados, sem `docs_root` ou com ele inacessível. `docs.dir` não está no canal reverso: a PWA não abre pastas. Com `docs_unreachable`, o aviso "<ambiente>: pasta de docs inacessível" vai para a faixa "Precisa de você" e para a aba Avisos, com o link para esta seção.
- **Visualizador de markdown (#167, ambiente 2.14):** os `.md` da sessão abrem numa aba da UI, em qualquer ambiente e também na PWA, sem copiar nada. O ambiente lê o arquivo (`file.read { session_id | project_id, path }` → `{ path, root, content, size, modified_at }`) só dentro das pastas permitidas: com `session_id`, a pasta da sessão, a worktree do work item e a pasta de docs do projeto (`<docs_root>/<owner>__<repo>`, que contém as dos épicos); com `project_id`, só a pasta de docs. Recusa, com a mensagem do motivo, caminho com `..`, caminho que sai das pastas (inclusive por symlink), extensão diferente de `.md` (no nome pedido e no destino do symlink), o que não é arquivo e arquivo acima de 1 MiB. A aba tem os modos **Formatado** (o mesmo pipeline sanitizado do "Ver issue", com os blocos ` ```mermaid ` desenhados como diagrama, no tema da UI; bloco inválido mostra o erro e o código, sem quebrar o resto) e **Raw**, **Recarregar** e o caminho e o ambiente de origem. O Mermaid roda com `securityLevel: "strict"`, rótulos em SVG puro e o SVG sanitizado. Entradas: os arquivos que o agente compartilhou (`share_file` do MCP, seção "Arquivos" do painel da sessão, lidos por `files.shared { session_id }` e atualizados pelo push `session_files`), Ctrl+clique (Cmd no macOS) num caminho `.md` da worktree ou da pasta de docs no console da sessão, e **Arquivos de docs** na tela Projeto (e **Arquivos .md do épico** no menu do épico), que lista os `.md` da pasta (`docs.list { project_id, epic? }`, até 500, sem pastas ocultas nem symlinks). `file.read`, `files.shared`, `docs.list` e o push `session_files` estão no canal reverso.
- **Visualizador de diff (#168, ambiente 2.15):** o código que o agente mudou abre numa aba da UI, em qualquer ambiente e também na PWA, sem acesso direto ao repositório: o ambiente calcula o diff na worktree do work item e só nela (`work_item_id`; o gestor, o #0 no clone principal e um caminho que não é worktree secundária registrada no clone do projeto são recusados). `git.diff { work_item_id, mode, commit? }` → `{ from, to, base_ref, files: [{ path, old_path, status, additions, deletions, binary, untracked }], truncated }`, com `mode` = `branch` (do merge-base com `origin/<base_branch>`, ou a `<base_branch>` local sem a remota, até a working tree: commits da branch mais o que não foi commitado), `uncommitted` (de `HEAD` até a working tree) ou `commit` (o commit contra o primeiro pai, ou contra a árvore vazia no commit inicial; o hash precisa ser um commit alcançável a partir do `HEAD` da worktree). Nos dois primeiros modos os arquivos novos não rastreados (fora do `.gitignore`) entram também, marcados `untracked`, por uma cópia temporária do index com `git add -N`: o index da worktree não muda. O patch de cada arquivo vem sob demanda (`git.diff_file { …, path, old_path? }` → `{ path, patch, too_large }`, até 1 MiB) e a lista de commits por `git.commits { work_item_id }` → `{ base_ref, merge_base, commits: [{ sha, short, subject, author, date, merge }], truncated }` (até 500). A aba tem o seletor de modo e de commit, a lista de arquivos com status e +/−, o diff unificado ou lado a lado (lembrado), realce de sintaxe e **Recarregar**; binários e diffs acima de 3000 linhas aparecem resumidos (o grande abre com **Mostrar mesmo assim**). Entradas: **Ver diff** no cabeçalho da sessão e na seção Work item do painel de contexto, no painel do work item da tela Projeto, na Revisão (item com PR aberto) e, na PWA, no painel da sessão e na lista da Revisão. Os três métodos estão no canal reverso.
- **Limpeza:** a limpeza do ambiente (`ctower clean`, `cleanup.run`) nunca toca em `docs_root`.
- **Backup:** como o `docs_dir` é a única cópia, o hub gera um pacote completo por dia, no `backup_dir` e no destino remoto (veja [Backup dos docs](#backup-dos-docs)).

#### Onde fica e por que uma cópia só

A pasta mora na máquina do hub (hoje o `hub.local`, Ubuntu; ex.: `/srv/ct-docs`), que é onde roda a maioria das issues (decisão 269 do épico #445). Os outros ambientes (o Mac, o WSL) a acessam por um compartilhamento Samba montado, e o `docs_root` de cada um aponta para a montagem. Sincronização (rsync, unison ou a nativa de cada sistema) foi descartada: acrescenta estado e conflitos. Com uma cópia só, uma exclusão vale para todos (decisão 262), e por isso o backup diário é a proteção (veja "Backup" abaixo). Os docs não vão para o repositório porque são material de trabalho (análises, prompts, evidências) que não deve entrar no histórico do git nem nos PRs, e precisam valer para todos os worktrees e sessões do projeto ao mesmo tempo.

#### Samba no hub (`provision.sh --docs-dir` e `--docs-samba`)

```bash
CT_DOCS_SAMBA_PASSWORD='<senha>' bash scripts/provision/provision.sh --hub --env --docs-dir /srv/ct-docs --docs-samba
# sem a variável, o script pede a senha no terminal (duas vezes)
```

- **`--docs-dir PASTA`** (com `--hub`): cria a pasta (fora do HOME, com `sudo`, já com dono e grupo do usuário do hub; modo 750) e o marcador `.ct-docs-root` na raiz, se faltar (vazio, do usuário do hub; um existente nunca é sobrescrito; o `cthubd` também o cria ao subir), e grava `docs_dir` no topo de `~/.config/cthub/config.toml` (troca um `docs_dir = ""` que já esteja lá). Com `--hub --env`, grava também `docs_root = PASTA` no `config.toml` do ambiente daqui, que lê a pasta direto, sem montagem, e roda `ctower restart` se o `ctowerd` já estava no ar (recusa com sessões vivas, como na ligação ao hub). A pasta é um caminho absoluto só com letras, números e `. _ / + @ -` (vai cru no TOML e no `smb.conf`); `~/` vira o HOME.
- **`--docs-samba`** (com `--hub`, só Linux): instala `samba` e `samba-vfs-modules` (salvo `--skip-packages`), cria o usuário do sistema `ctdocs` (sem login nem home), cria o mesmo usuário no Samba com a senha de `CT_DOCS_SAMBA_PASSWORD` (ou pedida no terminal; mínimo 8 caracteres; nunca como argumento; vai ao `smbpasswd` pelo stdin), grava o bloco `[ctdocs]` em `/etc/samba/ctdocs.conf`, acrescenta `include = /etc/samba/ctdocs.conf` ao `smb.conf`, confere com `testparm`, liga o `smbd` e o recarrega se algo mudou. Com o `ufw` ativo, libera o perfil `Samba` só para as mesmas faixas. Precisa da pasta: `--docs-dir` ou um `docs_dir` já no config do hub.
- **Acesso só da rede local:** `hosts allow` com o loopback e as faixas privadas (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `fe80::/10`, `fd00::/8`) e `hosts deny = ALL`; `guest ok = no` e `valid users = ctdocs`. Para montar também pela tailnet, rode com `CT_DOCS_SAMBA_HOSTS="<as faixas acima> 100.64.0.0/10"`. Outro nome de usuário: `CT_DOCS_SAMBA_USER`.
- **Dono dos arquivos:** `force user` e `force group` são o usuário do hub, que roda o `cthubd` (que lê a pasta no backup) e o `ctowerd` desta máquina. Tudo o que o Mac e o WSL gravam pela montagem fica com esse dono, e os três lados leem e escrevem a mesma coisa. O `ctdocs` não precisa de permissão na pasta.
- **Mac:** `vfs objects = catia fruit streams_xattr` guarda os metadados do Finder em atributos estendidos (sem arquivos `._*`), e `.DS_Store` não é gravado (`veto files`).
- **Idempotente:** rodar de novo não troca a senha de um usuário que já existe no Samba (troque com `sudo smbpasswd ctdocs`), não repete o `include` e só regrava o `ctdocs.conf` e recarrega o `smbd` se o conteúdo mudou. Um `docs_dir` diferente já configurado (no hub) ou um `docs_root` já configurado (no ambiente) fica como está, com aviso.
- **Reinício do hub:** o `cthubd` lê o `docs_dir` ao subir. Se ele já estava no ar, reinicie (`systemctl --user restart cthubd`); o script avisa no fim.

À mão, o mesmo:

```bash
sudo apt-get install -y samba samba-vfs-modules
sudo install -d -o "$USER" -g "$(id -gn)" -m 750 /srv/ct-docs
[ -e /srv/ct-docs/.ct-docs-root ] || touch /srv/ct-docs/.ct-docs-root   # marcador da raiz (o cthubd também cria)
sudo useradd --system --no-create-home --shell /usr/sbin/nologin ctdocs
sudo smbpasswd -a ctdocs                         # pede a senha
sudoedit /etc/samba/ctdocs.conf                  # o bloco abaixo
printf '\ninclude = /etc/samba/ctdocs.conf\n' | sudo tee -a /etc/samba/smb.conf
sudo testparm -s >/dev/null && sudo systemctl enable --now smbd && sudo systemctl reload smbd
```

```ini
[ctdocs]
   comment = Docs dos projetos do Control Tower
   path = /srv/ct-docs
   browseable = yes
   read only = no
   guest ok = no
   valid users = ctdocs
   force user = <usuário do hub>
   force group = <grupo do usuário do hub>
   create mask = 0664
   directory mask = 0775
   hosts allow = 127.0.0.1 ::1 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 fe80::/10 fd00::/8
   hosts deny = ALL
   vfs objects = catia fruit streams_xattr
   fruit:metadata = stream
   fruit:posix_rename = yes
   veto files = /.DS_Store/
   delete veto files = yes
```

Depois, `docs_dir = "/srv/ct-docs"` no `config.toml` do hub (e reinicie o `cthubd`) e, na mesma máquina, `docs_root = "/srv/ct-docs"` no do ambiente (e `ctower restart`). Teste de outra máquina da rede: `smbclient -L //hub.local -U ctdocs` lista o `ctdocs`. Um hub no macOS compartilha a pasta por Ajustes do Sistema › Geral › Compartilhamento › Compartilhamento de Arquivos; o `--docs-samba` recusa o macOS.

#### Montar no macOS (`/Volumes/ctdocs`, no login)

O macOS guarda a senha nas Chaves (Keychain) e um LaunchAgent monta o compartilhamento em todo login e o remonta se cair. Passo a passo em [`docs/ambiente-macos.md`](ambiente-macos.md), "Docs dos projetos":

1. **Primeira montagem, pelo Finder:** Ir › Conectar ao Servidor (⌘K), `smb://ctdocs@hub.local/ctdocs`, a senha do `ctdocs` e **Lembrar esta senha nas Chaves**. O volume aparece em `/Volumes/ctdocs`.
2. **Script de montagem** (`~/.local/bin/ctdocs-mount`, `chmod +x`): não faz nada se já está montado; senão, `mount volume` do AppleScript, que usa a senha das Chaves sem abrir janela:

   ```sh
   #!/bin/sh
   # Monta o compartilhamento dos docs em /Volumes/ctdocs (senha nas Chaves).
   mount | grep -q ' on /Volumes/ctdocs (' && exit 0
   exec osascript -e 'mount volume "smb://ctdocs@hub.local/ctdocs"'
   ```

3. **LaunchAgent** (`~/Library/LaunchAgents/ai.deep-ion.ctdocs-mount.plist`): roda o script no login (`RunAtLoad`) e a cada 5 min (`StartInterval`), o que remonta depois de uma queda da rede ou do hub. O launchd não expande `~`: use o caminho completo.

   ```xml
   <?xml version="1.0" encoding="UTF-8"?>
   <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
   <plist version="1.0">
   <dict>
     <key>Label</key><string>ai.deep-ion.ctdocs-mount</string>
     <key>ProgramArguments</key>
     <array><string>/bin/sh</string><string>/Users/SEU_USUARIO/.local/bin/ctdocs-mount</string></array>
     <key>RunAtLoad</key><true/>
     <key>StartInterval</key><integer>300</integer>
     <key>StandardErrorPath</key><string>/Users/SEU_USUARIO/Library/Logs/ctdocs-mount.log</string>
   </dict>
   </plist>
   ```

   ```sh
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/ai.deep-ion.ctdocs-mount.plist
   ```

   Na primeira vez, o macOS pode perguntar se o `NetAuthAgent` pode usar a senha das Chaves: **Permitir sempre**.
4. **`docs_root = "/Volumes/ctdocs"`** no `~/.config/ctower/config.toml` e `ctower restart`.

Com o compartilhamento desmontado, `/Volumes/ctdocs` não existe (nem o marcador `.ct-docs-root`), e o ambiente vê os docs como inacessíveis (nada é gravado no disco local). Se aparecer `/Volumes/ctdocs-1`, sobrou uma montagem antiga com o mesmo nome: desmonte as duas (`diskutil unmount /Volumes/ctdocs-1`) e rode o script. Alternativa sem script: arrastar o volume montado para Ajustes do Sistema › Geral › Itens de Início monta no login (abrindo uma janela do Finder), mas não remonta se cair.

#### Montar no Windows/WSL (`/mnt/ctdocs` ou `/mnt/<letra>`)

**Recomendado: `cifs` no `/etc/fstab` do WSL**, montado pelo systemd do próprio WSL (o `create-distro.ps1` liga o `systemd=true`), sem depender da sessão do Windows:

```bash
sudo apt-get install -y cifs-utils
sudo install -d -m 755 /mnt/ctdocs
sudo install -m 600 /dev/null /etc/ctdocs.cred
sudoedit /etc/ctdocs.cred              # duas linhas: username=ctdocs e password=<senha>
```

```text
# /etc/fstab — troque 1000 pelo seu uid/gid (id -u, id -g)
//hub.local/ctdocs  /mnt/ctdocs  cifs  credentials=/etc/ctdocs.cred,uid=1000,gid=1000,file_mode=0664,dir_mode=0775,vers=3.0,iocharset=utf8,_netdev,nofail,x-systemd.automount,x-systemd.mount-timeout=15  0  0
```

```bash
sudo systemctl daemon-reload && sudo systemctl restart remote-fs.target
ls /mnt/ctdocs                         # monta no primeiro acesso (x-systemd.automount)
```

O arquivo de credenciais é do root com modo 0600: a senha não fica no `fstab` (que todos leem) nem no histórico do shell. Com o `x-systemd.automount`, a montagem volta sozinha no primeiro acesso depois de uma queda (sem `mount` à mão) e um hub fora do ar faz o acesso falhar em vez de travar; e, como em qualquer montagem caída, a pasta vazia não tem o marcador `.ct-docs-root`, então o ambiente vê os docs como inacessíveis (`docs_unreachable`). Se `getent hosts hub.local` não responder dentro do WSL (o NAT do WSL 2 não resolve `.local`), use o IP do hub (reserva fixa no DHCP) no lugar do nome. Depois, `docs_root = "/mnt/ctdocs"` e `ctower restart`.

**Alternativa: unidade mapeada no Windows**, vista no WSL pelo `drvfs`. No Explorador, Este Computador › Mapear unidade de rede: letra `Z:`, pasta `\\hub.local\ctdocs`, **Reconectar ao entrar** e **Conectar usando credenciais diferentes** (usuário `ctdocs`, com **Lembrar minhas credenciais**: a senha fica no Gerenciador de Credenciais). O WSL não monta sozinho as unidades de rede:

```bash
sudo install -d -m 755 /mnt/z
echo 'Z: /mnt/z drvfs defaults,uid=1000,gid=1000,nofail 0 0' | sudo tee -a /etc/fstab
sudo mount /mnt/z
```

E `docs_root = "/mnt/z"`. A unidade só existe com o usuário logado no Windows e a reconexão feita; se ela não estiver conectada quando o WSL sobe, `/mnt/z` fica vazia: sem o marcador `.ct-docs-root`, o ambiente a vê como inacessível (`docs_unreachable`) e não grava nada ali, mas a montagem só volta com `sudo mount /mnt/z` depois de reconectar a unidade no Windows. Por isso o `cifs` com automount é o recomendado.

#### `docs_root` em cada ambiente e como conferir

| Ambiente | `docs_root` |
| --- | --- |
| Máquina do hub (`hub.local`) | o próprio `docs_dir` (ex.: `/srv/ct-docs`); `provision.sh --hub --env --docs-dir` já grava |
| Mac | `/Volumes/ctdocs` |
| WSL | `/mnt/ctdocs` (`cifs`) ou `/mnt/<letra>` (`drvfs`) |
| Ambiente sem docs | vazio (o padrão): nada é criado ali |

O `ctowerd` lê o `docs_root` ao subir: depois de mudar, `ctower restart`. Para conferir:

- **`env.info.docs`** (`{ root, reachable, warning? }`): `reachable: true` com o `root` esperado é o critério de pronto. `reachable` exige o marcador `<docs_root>/.ct-docs-root` (decisão 106). A UI mostra o selo "docs inacessíveis" no ambiente quando vem `warning: "docs_unreachable"` (#441); pelo hub, `hub.env.call { env, method: "env.info" }` lê o de qualquer ambiente com canal.
- **No terminal:** `ls -a <docs_root>` mostra o `.ct-docs-root` e as pastas `<owner>__<repo>` dos projetos (sem o marcador, a montagem caiu ou aponta para outra pasta); `mount | grep ctdocs` (macOS e Linux) mostra a montagem.
- **No log do ambiente** (`journalctl --user -u ctowerd`, `~/Library/Logs/ctower/ctowerd.AAAA-MM-DD.log`): `docs: docs_root ... inacessível (montagem caída?)` quando uma sessão subiu sem os docs.

`reachable` diz que a pasta abre em até 2 s **e** tem o marcador `.ct-docs-root`, que só existe no `docs_dir` do hub: uma pasta de montagem vazia (montagem caída) não passa, e o ambiente não grava nada no disco local no lugar do compartilhamento. Não apague o marcador; se sumir, o `cthubd` o recria ao subir (ou rode de novo o `provision.sh --hub --docs-dir`).

#### Modelos de pastas (`docs.project_dirs` e `docs.epic_dirs`)

Cada projeto liga os docs e define as pastas que o ambiente cria no campo `docs` do cadastro no hub:

```json
{ "method": "hub.projects.update", "params": { "owner": "deep-ion-ai", "repo": "control-tower",
  "docs": { "enabled": true, "project_dirs": ["analises", "especificacoes"], "epic_dirs": ["analise", "prompts", "evidencias"] } } }
```

O objeto `docs` inteiro substitui o anterior. As pastas são caminhos relativos (`analises/negocio` vale), sem `..`, sem nome oculto e no máximo 64 por lista; `README.md` não vale como pasta do épico. Mudar o modelo muda o `config_rev`: o ambiente recebe no próximo pull e cria as pastas novas (as que existem ficam, nada é renomeado nem apagado).

#### Backup

O `docs_dir` é a única cópia: o hub gera um pacote completo por dia, cifrado, no `backup_dir` e no destino remoto, mantendo os 7 mais novos. Configuração e restauração em [Backup dos docs](#backup-dos-docs) (seção 4); para trazer de volta um arquivo apagado, [Roteiro: recuperar um arquivo dos docs](#roteiro-recuperar-um-arquivo-dos-docs). Os pacotes ficam na máquina do hub e no remoto, nunca nas montagens dos outros ambientes.

### Sessões nos projetos Jira + GitLab

As sessões de um projeto Jira + GitLab (#351, spec `docs/superpowers/specs/2026-10-28-jira-gitlab.md` §7.5, §8.2 e §9) leem e comentam no Jira pelo jira-cli e abrem MR pelo glab, ambos do ambiente. O Control Tower não faz transição de status no Jira nem mescla MR.

- **Templates:** Configurações › Sessões tem três templates próprios (`templates.jira_issue`, `jira_epic` e `jira_project` no `ui.json`), escolhidos pelo rastreador do projeto. Os projetos GitHub continuam com os de sempre. Além de `{{kind}}`, `{{number}}`, `{{owner}}`, `{{repo}}`, `{{branch}}` e `{{protected}}`, todos os templates aceitam `{{key}}` (`#12` ou `PROJ-5450`), `{{title}}`, `{{base}}`, `{{jira_url}}`, `{{jira_project}}`, `{{forge_path}}` (`grupo/projeto/app`), `{{jira}}` e `{{glab}}`.
- **Credencial:** `{{jira}}` vira `JIRA_API_TOKEN="$(<comando de credencial do Jira>)" jira` (com `JIRA_CONFIG_FILE=<arquivo>` antes, quando configurado) e `{{glab}}` vira `GITLAB_HOST=<host> GITLAB_TOKEN="$(<comando de credencial do GitLab>)" glab`. O prompt leva o comando, nunca a senha: o shell do agente expande o `$(...)` só no processo do `jira`/`glab`. O token não entra no ambiente da sessão, no `launch_cmd` nem no ledger. O comando é o da fonte da conexão do projeto (o próprio comando, `ctower secret get NOME` no `secret` e a leitura da primeira linha no `file`), ou a sobrescrita do ambiente (veja "Conexões"). O prefixo é o `session_prefix` do descritor, montado no Rust a partir da conexão (`ResolvedConnections::jira_prefix` e `glab_prefix`, #277); a UI recebe `{{jira_url}}`, `{{jira}}` e `{{glab}}` prontos em `endpoints`. O prompt que chega ao ambiente com o comando da conexão do hub ganha o deste ambiente (`SharedCredentials::rewrite_prompt`).
- **Templates por projeto (#166):** cada projeto pode sobrescrever o template de cada tipo de sessão em **Configurações do projeto › Templates de sessão** (hub 1.13 e ambiente 2.13). O override fica no cadastro do hub (`session_templates: { issue, epic, project }` no `HubProject` e em `hub.projects.add|update`, o objeto inteiro substitui o anterior) e chega aos ambientes pelo `GET /sync/config`, então vale em todos os ambientes do projeto. Chave vazia (ou só espaços) = herdar. A resolução, na UI, é: override do projeto > template global do rastreador (`jira_*` ou os do GitHub, do `ui.json`) > padrão de fábrica. `issue` vale para issue, sub-issue e sub-tarefa. As variáveis são as mesmas. "Personalizar" parte do global; "Voltar ao global" grava a chave vazia. Na modal de início, o rótulo diz se o prompt veio do template do projeto ou do global, e "Editar template ›" abre o editor certo. Cada template aceita até 64 KiB. Hub anterior à 1.13 não mostra a seção (só o aviso); ambiente anterior à 2.13 não recebe o override e usa o global. O template do gestor e os prompts prontos do console continuam só globais.
- **O que os templates pedem:** ler com `jira issue view`, abrir o MR com `glab mr create -R <caminho> -s <branch> -b <base>` e, logo depois, comentar o link na issue com `jira issue comment add <KEY> 'MR aberto: <url>'`; criar issue (`jira issue create ... -P <épico>`, que liga ao épico pelo Epic Link, ou `-P <issue>` numa sub-tarefa) só com o ok do usuário. As convenções de cada projeto (formato do commit e do título do MR, branch, restrições de um épico) não ficam no template: vão nas regras do agente do projeto e do épico.
- **Variáveis da sessão:** `CTOWER_TRACKER=jira` em toda sessão do projeto, `CTOWER_ISSUE_KEY=<KEY>` na sessão de issue ou de épico, `GITLAB_HOST` e, se configurado, `JIRA_CONFIG_FILE`. `CTOWER_ISSUE` (o `Closes #n` do `gh pr create`) só existe nos projetos GitHub.
- **Guarda-corpo:** com `CTOWER_TRACKER=jira`, o hook **bloqueia** `jira issue move|edit|delete|assign|link|unlink|clone|worklog|watch` (e os apelidos, como `transition`), `jira epic add|remove` e `jira sprint add|close`, e **pede confirmação** (`permissionDecision: "ask"`) para `jira issue create` e `jira epic create`. Leitura (`view`, `list`, `epic list`, `me`, `serverinfo`) e `jira issue comment add` passam. O `glab mr merge` é sempre bloqueado (#350).
- **Atribuição:** com `attribution` desligada no projeto, o `settings.json` da sessão ganha `"attribution": { "commit": "", "pr": "" }` e `"includeCoAuthoredBy": false`, e o Claude Code não põe o `Co-Authored-By` nem o rodapé no commit e no MR. As duas chaves foram conferidas no schema de settings do Claude Code 2.1.312 (`includeCoAuthoredBy` está marcada como antiga, ainda lida).
- **Prontidão:** ao iniciar a sessão, a modal lê o `env.info.trackers` do ambiente escolhido e avisa o que falta no jira-cli e no glab (ou que o ambiente ainda não conferiu), com a instrução de cada item. Não bloqueia: a sessão inicia mesmo assim.

### Sessões nos projetos GitLab + GitLab

As sessões (épico #460) leem e criam issues e abrem MR pelo glab do ambiente. Não há templates próprios: valem os do GitHub, cujo padrão cita `gh issue view`, e o system prompt traz os comandos do `glab` com a credencial da conexão. Para o prompt inicial falar de glab e MR, ajuste o template do projeto.

- **Variáveis:** `CTOWER_TRACKER=gitlab`, `GITLAB_HOST`, `CTOWER_ISSUE` (sessão de issue) e `CTOWER_ISSUE_REF` (`acme/acme-web#12`; issue ou épico).
- **Fechamento:** a issue fecha quando o MR com `Closes #n` é mesclado. O Control Tower não edita nem muda o status.
- **Guarda-corpo:** bloqueia `glab issue update|close|reopen|delete|subscribe|board`, a escrita em issue pelo `glab api` e o `glab mr merge`; pede confirmação para criar issue; libera leitura e nota; exige `Closes #n` (ou `--related-issue`) no `glab mr create` da sessão de issue.

### Modo autônomo e a branch `wip/autonoma`

O modo autônomo (#181, épico #178; hub 1.15 e ambiente 2.16) dá ao projeto uma branch de integração, separada da base, onde as sessões autônomas mesclam as issues que implementam. Quem leva a branch para a base é sempre a pessoa, pelo PR rascunho. Com o modo desligado, nada muda no projeto.

- **Ambiente autônomo:** só um ambiente marcado como autônomo roda o modo. Marque em **Hub › Ambientes**, coluna Autônomo, ou com `hub.envs.set_autonomous { env, autonomous }` (`env` = `env_id` ou nome; `HubEnv.autonomous`). Desmarcar um ambiente que roda o modo ligado de algum projeto é recusado.
- **Cadastro:** em **Configurações do projeto › Modo autônomo**, ou `hub.projects.update { owner, repo, autonomy: { enabled, env_id, branch, base_branch, strategy } }` (o objeto inteiro substitui o anterior). `env_id` aceita também o nome e precisa ser de um ambiente autônomo **atribuído** ao projeto. `branch` vazia = `wip/autonoma`; `base_branch` vazia = a base do projeto (uma base própria é conferida no GitHub). `strategy` é `merge` (padrão) ou `rebase`. A branch não pode ser a própria base nem uma branch protegida, porque o agente mescla nela. Por enquanto, só projetos GitHub. Remover a atribuição do ambiente do modo desliga o modo, mantendo as escolhas.
- **Ao ligar:** o modo chega aos ambientes pelo `GET /sync/config` (`ConfigProject.autonomy`; só o do modo recebe `autonomy_runner: true`). Na aplicação, o ambiente do modo cria a branch a partir da base, se faltar, e abre o PR rascunho `wip/autonoma → <base>`. A branch recém-criada é igual à base, e o GitHub recusa o PR sem commits (`422` "No commits between"): sem commit vazio, o relato fica `ok` com `pr_pending: true` e a mensagem "o PR rascunho abre depois do primeiro merge na wip/autonoma". Não é erro e não bloqueia o agendador; cada alinhamento (na aplicação da configuração, no `autonomy.align` e antes de cada issue autônoma) tenta abrir o PR de novo, e ele aparece no primeiro alinhamento depois do merge do primeiro PR na branch. Outra falha ao abrir o PR também não impede nada: vai na mensagem do relato `ok`. Num projeto fora do GitHub, o MR rascunho fica para a pessoa.
- **Relato e aviso:** o ambiente do modo manda o estado da branch na fotografia do projeto (`ProjectChange.autonomy`, opcional), e o hub mostra o do ambiente do modo em `HubProject.autonomy_report` (`state` = `ok`, `conflict` ou `error`, a mensagem, os arquivos em conflito, o link do PR e `pr_pending`, ausente nos relatos anteriores = `false`). Com `conflict`, a Visão geral e a seção do modo mostram o aviso "wip/autonoma em conflito com a base", e nenhuma issue autônoma começa até alguém resolver (uma sessão do projeto, iniciada pela pessoa, que traz a base para a branch). Com `error` (ex.: o push da branch recusado), a seção do modo e a Visão geral do projeto mostram o erro, e o agendador também não inicia issues no projeto até a branch voltar a alinhar (veja "Agendador do piloto automático").
- **Status das issues:** o PR de uma issue para a branch de integração, aberto, leva a issue a `em_revisao`, como sempre; mesclado, ela **continua** em `em_revisao` (causa `autonomy_pr_merged`). Quando o PR da branch para a base é mesclado, as issues que tinham entrado nela vão a `concluido` (causa `autonomy_merged`). O hub e os ambientes aplicam a mesma regra no sync do GitHub; um ambiente anterior à 2.16 não conhece a branch e conclui a issue no merge para ela.
- **Para o agendador (#183):** a sessão autônoma é o `session.start` de sempre, pelo canal reverso, com `autonomous: true`, no ambiente do modo (`HubProject.autonomy.env_id`). Antes de iniciar, o ambiente alinha a branch com a base; em conflito, responde o erro `-32050` (`AUTONOMY_CONFLICT`) e a issue não começa. `autonomy.align { owner, repo }` (também pelo canal) só alinha e devolve o relato. O agendador chama **sem `prompt`** (`{ owner, repo, gh_number, title, autonomous: true }`, ambiente 2.19, #191; `owner` e `repo` porque o limite de trabalho em andamento do hub confere o projeto por eles; `title` do espelho do hub, porque logo depois da atribuição o espelho do ambiente ainda não tem a issue e o `session.start` sem `title` é recusado com `-32602`): o ambiente monta o prompt com o template autônomo do projeto ou o padrão (veja "Modo autônomo" em docs/ambiente.md).
- **Template da sessão autônoma (#191):** `session_templates.autonomous` no `hub.projects.update` (o objeto `session_templates` inteiro, como nos outros templates; até 64 KiB; vazio ou só com espaços = o padrão do `ct-core`), editável em **Configurações do projeto › Modo autônomo**, com o padrão como placeholder. Só o ambiente renderiza esse template. Um hub sem o campo no `HubProject.session_templates` (anterior à #191) descarta a chave, e a UI não mostra o campo.


### Sessão de release

A sessão de release (#204; hub 1.24 e ambiente 2.23) conduz a release do projeto pelo fluxo do release-please, com merges e aprovações determinísticos pelo `ctower release`. O fluxo, as etapas e as permissões do token estão em [`release.md`](release.md#pelo-control-tower-a-sessão-de-release-204).

- **Cadastro:** em **Configurações do projeto › Release**, ou `hub.projects.update { owner, repo, release: { enabled, flow, source, target, release_pr_branch, back_merge, approve_pending_runs, token_secret, timeouts: { release_pr, runs, publish, back_merge } } }` (o objeto inteiro substitui o anterior; campo ausente = padrão). Padrão: desligada, `release-please`, `develop → main`, `release-please--branches--{target}`, back-merge e aprovação dos runs ligados, secret `CT_RELEASE_GH_TOKEN` e 30 min por espera (de 1 a 1440). Só projetos GitHub + GitHub: num projeto Jira + GitLab ou GitLab + GitLab o hub recusa o campo, mesmo desligado (`-32000`), e a UI não mostra a seção nem o botão. Ao ligar, o hub confere no GitHub que `source` e `target` existem. Fica em `HubProject.release` (hub.db 42) e chega aos ambientes pelo `GET /sync/config` (`ConfigProject.release`, ledger.db 25); o padrão não vai no JSON.
- **Secret reservado:** com a release ligada, o secret de `token_secret` (do projeto ou global) só vai para a sessão de release, como variável com o próprio nome e como `GH_TOKEN` (no lugar de um `GH_TOKEN` do hub). Nas outras sessões do projeto ele não entra no ambiente do processo, não aparece na instrução ao agente e o `ctower secret get` responde "não existe para o projeto da sessão" (`404`). Desligada, vale como qualquer secret.
- **Prévia:** `hub.release.status { owner, repo }` devolve `HubReleaseStatus { enabled, token_secret, secret_present, status, error }`: a configuração, se o secret existe no escopo do projeto (nunca o valor) e o estado da release no GitHub (`ReleaseStatus`: diferença de conteúdo `source`×`target` pelas árvores, commits à frente de cada lado, PRs abertos de promoção, release e back-merge, runs em `action_required` nos heads deles, a release mais recente e a próxima etapa). Lê com o token do GitHub do hub, só leitura; com o GitHub fora, `status: null` e o erro em `error`. Também no `/web/ws`.
- **Início:** só pela UI, com `session.start_release { project_id | owner+repo, prompt, ... }` no ambiente (também pelo canal, `hub.env.call`). O ambiente recusa projeto sem a release ligada, sem o secret no cache de secrets e com outra sessão de release viva no projeto (`RELEASE_BUSY`, `-32053`).

## 3. Ligar um ambiente ao hub

O ambiente precisa do hub para executar: sem `hub_url` e `hub.token`, o `ctowerd` sobe sem projetos (`projects.list` e `dashboard.get` vazios, `env.info.hub_config.linked = false`, aviso no log e em **Configurações → Projetos**). `session.start` e `session.start_project` são recusados com:

```
ambiente não ligado a um hub: configure hub_url e grave o token com "ctower hub set-token"
```

Hooks, MCP e `session.resume` das sessões que já existiam continuam, para não perder trabalho no meio da migração ou de um erro de config. Ligado ao hub, iniciar sessão num projeto fora do cache (não atribuído ou desatribuído) é recusado com `projeto não atribuído a este ambiente: <owner>/<repo>`. A sessão de planejamento do projeto e as de issue não mudam, só que valem apenas para os projetos atribuídos.

1. **No hub**, gere o token de sync do ambiente (o hub guarda só o hash):

   ```bash
   cthubd add-env notebook     # imprime o token e o env_id (duas linhas); rodar de novo troca o token e mantém o env_id
   cthubd add-env --env-id <uuid> notebook   # prende o token ao env_id que o ambiente já usa (ledger existente)
   cthubd add-env --no-replace notebook   # sai com 3 se "notebook" já tem token
   ```

2. **No ambiente**, grave o token e aponte o hub:

   ```bash
   printf '%s\n%s\n' <token> <env_id> | ctower hub set-token   # grava hub.token (0600) e env_id
   ```

   Um ambiente que já rodou o `ctowerd` tem `env_id` próprio (`~/.config/ctower/env_id`) e o ledger dele foi gravado com esse id: gere o token com `cthubd add-env --env-id <esse id> notebook`. O `set-token` recusa um `env_id` diferente do que o ambiente já usa. Na mesma máquina do hub, `cthubd add-env notebook | ctower hub set-token` grava as duas linhas de uma vez (o `provision.sh` faz isso).

   ```toml
   # ~/.config/ctower/config.toml
   env_name = "notebook"
   hub_url = "http://mac-mini.tailnet:7879"
   retention_days = 30        # poda dos work items inativos; 0 desliga
   ```

3. Reinicie o daemon (`ctower restart`). O token nasce preso ao `env_id` (gerado no hub para um nome novo; o mesmo de antes ao girar o token de um nome existente). Um `X-Ctower-Env-Id` diferente é recusado com `403` já no primeiro uso, então um token girado não pode ser preso a outro ambiente. Só um token de instalação anterior ao #195, sem `env_id`, ainda se prende no primeiro uso, com aviso no log; girá-lo com `add-env` o prende na hora.

4. **Token de agente** (gestor de projetos, análise de dependências do piloto e sessão de plano da execução de épico): o token (`cta_...`) só lê `/agent/v1/*` e registra propostas. **O hub o entrega sozinho (#341):** o ambiente sem `~/.config/ctower/hub-agent.token` manda `X-Ctower-Agent-Token-Request: 1` no `GET /sync/config`, e o hub gera um token novo para o ambiente (o nome do token de sync) e o devolve em `agent_token`, cifrado só para a chave age do ambiente (a mesma da entrega de secrets). O ambiente grava o arquivo (0600). Também sem o arquivo, uma ferramenta que precisa do token puxa a configuração antes de falhar; e um `401` (token revogado no hub) apaga o arquivo, pede outro e repete a chamada uma vez. Para adiantar, `ctower hub sync` no ambiente. À mão, continua valendo: no hub, `cthubd agent-token notebook`; no ambiente, `echo <token> | ctower hub set-agent-token`. O `ctowerd` lê o arquivo a cada chamada, sem restart. O token vale depois do primeiro envio do ambiente (fica preso ao mesmo `env_id` do token de sync). Gerar de novo troca o token, e o anterior deixa de valer na hora.

Para revogar: `cthubd revoke-env notebook` no hub. Isso corta o envio, o pull da configuração e o token de agente. `cthubd revoke-agent-token notebook` invalida só o token de agente; como o ambiente continua ligado, ele recebe outro no próximo pedido. Para cortar o acesso de agente de vez, revogue o ambiente.

### API de leitura para agentes (`/agent/v1`)

Só o token de agente entra (o de sync e o de UI recebem `401`, e o de agente recebe `401` no `/sync/*` e no `/ws`). Toda chamada leva `X-Ctower-Env-Id`. As respostas trazem só títulos, estados e números, e as listas têm `limit` (padrão 50, máximo 200) e `truncated`. Nenhuma rota muda prioridade nem status: a única escrita é criar proposta pendente.

| Rota | Conteúdo |
|---|---|
| `GET /agent/v1/overview` | projetos (na ordem entre projetos) com contagem por status e por prioridade, PRs abertos, decisões pendentes, sinais e atribuições; ambientes |
| `GET /agent/v1/projects/{owner}/{repo}?include_closed&limit` | árvore do projeto (épicos e sub-issues) |
| `GET /agent/v1/work-items/{owner}/{repo}/{number}?events` | item, pai, sub-issues, sessões, PRs, eventos e decisões |
| `GET /agent/v1/ranking?owner&repo&priority&limit` | ranking do portfólio (`hub.ranking.get`) |
| `GET /agent/v1/health?owner&repo&min_severity` | sinais de saúde, por padrão a partir de `aviso` |
| `GET /agent/v1/decisions?owner&repo&number&scope&origin&unreviewed&since&limit` | decisões, da mais nova para a mais velha |
| `GET /agent/v1/proposals?state&owner&repo&limit` | propostas do gestor, por padrão as pendentes (`state=todos` traz todas) |
| `POST /agent/v1/proposals` | cria uma proposta pendente (`kind`, `owner`, `repo`, `number`, `proposed`, `justification`), com a sessão em `X-Ctower-Session` |

### Propostas do gestor

O gestor só propõe mudanças de prioridade (`{ "priority": "P1", "before"?: n, "after"?: n }`), de status manual (`backlog`, `bloqueado`, `pausado`, `concluido`) e do modelo e esforço do agente na issue (`model`, abaixo). Quem aprova ou rejeita é o usuário, na UI do hub (`hub.proposals.list` e `hub.proposals.decide { id | ids, approve, note? }`). O hub aplica a aprovação na mesma transação e registra uma decisão `orientada` no work item. A proposta vira `obsoleta` quando o valor atual do alvo muda, quando chega outra do mesmo tipo para o mesmo alvo e depois de 14 dias pendente. O hub aceita no máximo 100 pendentes. As UIs conectadas recebem `hub.proposals.changed` quando a lista muda.

### Ideias das Discussions

Hub 1.38 (#128, épico #135). **Hub › Propostas do gestor** também mostra as ideias: as discussions abertas da categoria Ideias (slug `ideas` ou `ideias`) dos projetos com issues no GitHub, das mais votadas para as menos. Não são propostas do gestor: não expiram, não contam no limite de 100 e o agente não as vê.

- **Leitura:** pelo sync do hub, no máximo a cada 10 minutos por projeto, ou já no **Sincronizar este projeto**. São lidas até 300 ideias por projeto, as atualizadas por último. A discussion fechada no GitHub sai da lista. `hub.ideas.list` devolve as ideias e, em `sources`, os projetos com bloqueio ou falha de leitura. As UIs releem no push `hub.proposals.changed`.
- **Aprovar:** abre o título e o corpo para editar (`hub.ideas.get` lê o texto na hora). `hub.ideas.decide { id, approve: true, title, body }` cria a issue com o rótulo de aprovação do projeto e o link da discussion, e comenta na discussion, que continua aberta. O texto vem de fora e vai para o agente: revise antes.
- **Rejeitar:** `hub.ideas.decide { id, approve: false, note }` comenta o motivo e fecha a discussion como `OUTDATED` (o GitHub não tem "recusada"). Reaberta no GitHub, ela volta à lista.
- **Falha no meio:** a decisão vale a partir do primeiro passo. Se o segundo falhar (o comentário da aprovada, o fechamento da rejeitada), a ideia fica "incompleta", e repetir a decisão faz só o que faltou. Sem resposta do GitHub no primeiro passo, confira lá antes de repetir.
- **Token:** o da conexão GitHub do projeto, de uma conta com o papel Write. Clássico: escopo `public_repo` (ou `repo`, em repositório privado). Fine-grained: **Issues** e **Discussions** com leitura e escrita. Sem isso, as ações ficam desabilitadas com o motivo. O token fine-grained não informa as permissões: a falta só aparece na primeira tentativa, que bloqueia as decisões do projeto por uma hora ou até o **Sincronizar este projeto**.

### Modelo e esforço por issue

Cada work item do hub pode ter o modelo e o esforço do agente (#182), colunas só do hub como a prioridade. O modelo é um alias de `--model` (`fable`, `opus`, `sonnet`, `haiku`) e o esforço, um nível de `--effort` do Claude Code (`low`, `medium`, `high`, `xhigh`, `max`). Esforço sem modelo é recusado.

- **Na tela da issue:** o botão **Modelo** mostra e muda os dois (`hub.workitem.set_model { owner, repo, number, model | null, effort | null, reason? }`; `model: null` limpa). O histórico fica no evento `model_set`, e as propostas `model` pendentes do item viram `obsoleta`.
- **Proposta `model`:** o gestor (`portfolio_propose` com `kind: "model"`) e a sessão de planejamento que acabou de criar a issue (ferramenta `issue_propose_model` do MCP, pelo token de agente do ambiente) sugerem `{ "model": "opus", "effort"?: "high" }`, com justificativa. Ela aceita issue ainda fora do espelho (a recém-criada); só a fechada é recusada. Aprovar uma issue ainda fora do espelho falha até o próximo sync.
- **Aprovar com outro valor:** só na proposta `model`, `hub.proposals.decide { id, approve: true, value: { model, effort } }` grava o valor escolhido, não o proposto. A proposta guarda o escolhido em `chosen`, e a decisão `orientada` no work item diz que foi aprovada com valor alterado. `value` não vale em lote (`ids`).
- **Início da sessão:** a modal de início já vem com o modelo e o esforço da issue, e o ambiente passa `--model` e `--effort` ao `claude` (`session.start` e `session.start_project` aceitam `effort`). Pelo hub (`hub.env.call` com `session.start` e `owner`, `repo`, `gh_number`), o que faltar nos parâmetros é completado com o da issue. A retomada segue com o modelo e o esforço da sessão original. Vale também na sessão autônoma (`session.start` com `autonomous: true`), inclusive quando o hub completa os parâmetros.
- **Selo na árvore:** num projeto autônomo, a issue aberta sem modelo mostra o selo "sem modelo", porque o agendador do piloto automático (#183) só inicia issue com modelo. O modo autônomo é o `HubProject.autonomy.enabled` (#181); num hub anterior, o selo não aparece.
- **Compatibilidade:** os campos são opcionais. Hub anterior não manda `model`, `effort` nem `chosen`, e a UI trata a ausência como "sem modelo". Ambiente anterior ignora `effort`.

### Pull da configuração

O ambiente puxa do hub a configuração dos projetos atribuídos a ele, no boot e a cada `config_pull_interval_secs` (padrão 60; `0` desliga o laço), e também em `ctower hub sync` e `hub.sync.now`, que puxam e depois enviam o outbox.

```toml
# ~/.config/ctower/config.toml
config_pull_interval_secs = 60
repos_root = "~/projetos"     # repo_path vazio na atribuição = <repos_root>/<repo>
docs_root = ""                # pasta de docs dos projetos (#440); vazio = sem docs neste ambiente
secrets_max_age_hours = 24    # idade da configuração que dispara o aviso no spawn; 0 desliga
```

- **Pedido:** `GET <hub_url>/sync/config?since=<config_rev local>&epoch=<config_epoch local>`, com o token de sync e o cabeçalho `X-Ctower-Env-Id`. Divergir do `env_id` preso ao token dá `403`, já no primeiro uso; só um token de instalação antiga (sem `env_id`) fica preso ao do cabeçalho, com aviso no log.
- **Resposta:** `{ config_rev, config_epoch, changed: false }` quando nada mudou na mesma época; senão `{ config_rev, changed: true, projects, removed, connections, connection_names }`. `projects` é o **conjunto completo** atribuído ao ambiente (`owner`, `repo`, `name`, `base_branch`, `protected_branches`, `repo_path`, `rev` e, desde a #440, `docs`; o ambiente trata a falta dele como docs desligados; desde a #423, `previous`, os nomes anteriores do repositório, se houver); `removed`, as atribuições deste ambiente removidas depois de `since` (inclusive as de projetos excluídos). Projetos não atribuídos nunca aparecem.
- **Época:** `config_epoch` é aleatória e o `cthubd restore` sorteia outra. Um hub restaurado pode voltar ao mesmo `config_rev` com outro conteúdo; com a época diferente, o hub responde sempre o conjunto completo.
- **Cache:** a tabela `project` do `ledger.db` vira cache **somente leitura**: `config_rev` (nulo = projeto local legado), `unassigned_at` e o último relato. O `/ws` do ambiente não tem métodos para criar, editar ou excluir projetos, e o ambiente não envia mais `project_removed` (o hub ainda aceita e ignora o de ambientes antigos). Gravar o cache nunca põe fotografia de projeto no outbox; só o relato sobe. `projects.list` traz só os atribuídos; `projects.list { unassigned: true }`, os desatribuídos.
- **Aplicar:** o pull só grava o cache; a aplicação roda à parte (uma por vez) e nem o pull seguinte nem o envio do outbox esperam por um clone. `hub.sync.now` valida na hora as atribuições cujo clone já existe (o relato vai no mesmo envio), dispara o clone das demais em segundo plano e devolve em `config.pending_applies` quantas estavam pendentes; o relato de um clone novo vai ao hub no envio seguinte (o laço de envio roda a cada 5 s). Para cada atribuição nova, alterada ou com erro, o ambiente clona com o `gh` (o mesmo fluxo do cadastro por URL) ou valida o clone existente (precisa ser um clone de `owner/repo`) e relata `ok` ou `error` com a mensagem e o `applied_rev`. Atribuição com erro é tentada de novo a cada pull, sem repetir o relato igual. O caminho efetivo é resolvido de novo em todo pull: mudar `repos_root` (ou o `HOME`) no ambiente faz a atribuição voltar a pendente, ser clonada ou validada no caminho novo e relatada. Mudar `base_branch` ou as protegidas no hub só atualiza o cache, sem reiniciar o daemon; as sessões iniciadas depois (e o guarda-corpo delas) usam o cache novo.
- **Remover:** todo projeto do cache que não veio em `projects` ganha `unassigned_at` e sai da lista. O clone, os worktrees e as sessões ficam; a limpeza é à mão. O espelho do GitHub do ambiente (`issue_cache`, `pr_cache`) só sincroniza os atribuídos.
- **Primeiro pull:** projetos locais legados que vieram em `projects` são casados por `owner/repo` e mantêm o `id` local (o histórico continua ligado a eles). Legados que o hub não atribuiu ganham `unassigned_at` ("projeto local fora do hub"), sem nada ser apagado do disco.
- **Hub antigo:** `404` em `/sync/config` (o `ctowerd` com `hub = true` do #64, durante a migração) não é erro: os projetos locais legados continuam valendo até o primeiro pull que responder, e `hub_config.legacy_hub` fica `true`.
- **Concluídos do hub (#298):** o status dos work items não move o `config_rev`, então o `concluido` marcado à mão na tela Hub vem por `GET <hub_url>/sync/done` (mesmos cabeçalhos): o conjunto completo dos work items `concluido` dos projetos atribuídos. O `ctowerd` o pede em todo ciclo do pull e substitui o cache `hub_done` do `ledger.db`; `ct_sessions::completion::completion` o usa como sinal `work item concluído` (um PR aberto da branch ainda vence). `404` = hub antigo, ignorado.

### Secrets do ambiente

O hub entrega a cada ambiente os secrets e as variáveis globais e dos projetos atribuídos a ele, junto do pull da configuração (#184). Projetos não atribuídos nunca saem do hub.

- **Chave do ambiente:** o `ctowerd` gera no primeiro pull uma identidade age própria em `~/.config/ctower/env.key` (`0600`) e manda a chave pública em todo `GET /sync/config`, no cabeçalho `X-Ctower-Env-Pubkey`. O hub guarda a chave pelo `env_id` (tabela `env_key` do `hub.db`); só o token preso àquele `env_id` chega a ela. O registro do ambiente é só o `cthubd add-env` no hub, então a chave vai no pull, que roda no boot.
- **Entrega:** quando a resposta é de mudança (`changed: true`, inclusive com a época diferente), ela leva em `secrets` o arquivo age em base64 com o **conjunto completo** das entradas, cifrado só para a chave do ambiente. Se a chave pública mudou desde a última entrega, o hub responde `changed: true` mesmo com `since` em dia. Por dentro, o plaintext é `{"format": 1, "config_rev": N, "entries": [{scope, name, kind, value, rev, updated_at}]}`. Sem o cabeçalho (ambiente antigo), não há `secrets`; hub antigo não manda o campo, e o ambiente segue sem cache.
- **Cache:** o ambiente grava o arquivo recebido como está em `~/.local/share/ctower/secrets-cache.age` (`0600`, escrita atômica), depois de conferir que ele abre com `env.key`. Como o conjunto é completo, remover uma atribuição tira do cache os secrets do projeto no pull seguinte. Com o hub fora do ar, vale o último cache (veja "Secrets nas sessões" para o aviso de idade). `hub.sync.now` e `ctower hub sync` mostram em `config.secrets` quantas entradas chegaram.
- **Revogar:** `cthubd revoke-env` corta o pull (`401`) e apaga a chave pública do ambiente no hub. O cache do ambiente fica como estava; apague `secrets-cache.age` à mão se a máquina saiu de uso. Se a máquina foi perdida, siga o [roteiro](#roteiro-perda-de-uma-máquina-de-ambiente).
- **Trocar a chave:** `ctower secrets rotate-env-key` gera uma identidade nova, recifra o cache para ela (continua usável offline), troca `env.key` e puxa a configuração; o hub reentrega para a chave nova. Com o `ctowerd` fora do ar, o comando troca a chave ali mesmo e o hub recebe a nova no próximo pull.

### Secrets nas sessões

No spawn e no resume de uma sessão (#166), o `ctowerd` lê o cache, resolve as entradas globais e as do projeto da sessão (`owner/repo`; por nome, a do projeto sobrepõe a global) e as passa como variáveis de ambiente do processo do agente, ao lado das `CTOWER_*`.

- **Onde os valores vão:** só no ambiente do processo. Não entram em `session.launch_cmd`, nos eventos do `ledger.db`, nos arquivos da sessão (`mcp.json`, `settings.json`) nem nos logs, que citam só nomes.
- **Nomes reservados:** `CTOWER_*` (o que o daemon exporta: `CTOWER_SESSION`, `CTOWER_URL`, `CTOWER_TOKEN`, `CTOWER_SESSION_TOKEN`, `CTOWER_PROTECTED`, `CTOWER_SPOOL_DIR`, `CTOWER_ISSUE`, `CTOWER_SESSION_KIND`, `CTOWER_TRACKER`, `CTOWER_ISSUE_KEY` e `CTOWER_ISSUE_REF`), `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`, `COLORTERM`, `COLUMNS`, `LINES`, `PWD`, `OLDPWD`, `LANG`, `LC_*`, `LD_*`, `DYLD_*`, `CLAUDE_CONFIG_DIR` e `CLAUDECODE` (`ct_secrets::is_reserved_name`). O hub recusa gravá-los (`hub.secrets.set` responde `-32602`, "nome reservado") e a UI avisa antes de enviar. Um reservado que já esteja no cache é ignorado no spawn, com aviso no log só com o nome; de qualquer forma, as `CTOWER_*` do daemon vêm por último e sempre vencem.
- **Quando uma mudança chega ao ambiente:** ao gravar ou remover um secret ou variável (`hub.secrets.set|delete`), o hub avisa pelo canal reverso (`hub.config.changed`) os ambientes que recebem aquele escopo: no global, todos com canal aberto; no de projeto, os com canal aberto e atribuição ativa do projeto. O `ctowerd` puxa a configuração na hora, sem esperar `config_pull_interval_secs`, e o cache fica em dia em poucos segundos. Ambiente sem canal (ou de versão anterior à 2.13) recebe no próximo intervalo.
- **Quando uma mudança vale:** as variáveis de ambiente do processo são as do spawn ou do resume (o ambiente de um processo não muda depois que ele sobe). O valor **atual** fica disponível na hora pelo `ctower secret get` (abaixo), sem encerrar a sessão. Para trocar também a variável de ambiente, encerre e retome a sessão.
- **`ctower secret get NOME`** (#165): dentro da sessão, imprime no stdout o valor atual de `NOME` no cache para o projeto da sessão (globais e do projeto; por nome, o do projeto sobrepõe o global, como no spawn), sem quebra de linha. Vale para `secret` e `variable`. O uso é dentro do próprio comando, `curl -H "Authorization: Bearer $(ctower secret get API_JWT)" ...`, para o valor nunca aparecer na saída. Erros vão para o stderr, sem valor: nome inexistente, só de outro projeto ou reservado sai com `2` ("não existe para o projeto da sessão"; não diz se o nome existe em outro projeto); fora de uma sessão, token recusado, `ctowerd` fora do ar, cache ausente ou ilegível sai com `1`. Cache ilegível dá a mesma mensagem e o mesmo alerta `secrets_unavailable` do spawn.
- **Token da sessão:** no spawn e no resume, o `ctowerd` gera um token próprio da sessão (32 bytes aleatórios), guardado só em memória e exportado como `CTOWER_SESSION_TOKEN`; ele deixa de valer quando o processo sai. O `ctower secret get` chama `POST /session/secret {name}` com `Authorization: Bearer <token da sessão>`, e a sessão vem só do token: o cabeçalho `X-Ctower-Session` é ignorado, então uma sessão não lê os secrets de outro projeto trocando o cabeçalho. Respostas: `200` com o valor em texto puro, `401` token ausente ou inválido, `400` nome inválido, `404` nome que não vale para a sessão, `503` sem cache ou cache ilegível. O MCP e os hooks continuam com o token do daemon (`hook.token`) e o `X-Ctower-Session`: nenhum dos dois devolve secrets.
- **`ctower secret list [--json]`** (#454): dentro da sessão, lista só os metadados das entradas que valem agora para ela, nunca os valores (nem os das variáveis). Uma linha por entrada, com nome, tipo (`secret`/`variável`), escopo (`projeto`/`global`) e data da última mudança (`AAAA-MM-DD` em UTC; `-` se o hub não registrou):
  ```
  ACME_API_TOKEN  secret    projeto  2026-12-10
  ACME_BASE_URL   variável  global   2026-11-02
  ```
  Com `--json`, um array com `name`, `kind` (`secret`/`variable`), `scope` (`project`/`global`), `updated_at` (ms desde a época Unix, ou `null`) e `injected` (se foi para o ambiente do processo no spawn). A resolução e os filtros são os do spawn e do `secret get`: globais mais as do projeto (a do projeto sobrepõe a global pelo nome), o gestor vê só as globais, e ficam de fora os nomes reservados e o secret exclusivo da release fora da sessão de release. Como lê o cache atual, uma entrada criada no hub depois do spawn aparece depois do pull que a entregou (com `injected: false`). Sem entrega do hub ainda, a lista sai vazia com aviso no stderr. Fora de uma sessão, token recusado, `ctowerd` fora do ar ou cache ilegível: mensagem no stderr e saída `1`. Chama `POST /session/secrets` com o token da sessão (`X-Ctower-Session` também é ignorado); a resposta é `200` com `{"delivered": bool, "entries": [...]}`, `401` ou `503`. O log registra só que a sessão listou, sem os nomes.
- **Instruções do agente:** a sessão que recebeu secrets ou variáveis ganha no system prompt a lista dos nomes (nunca valores) e a orientação de usar `$(ctower secret get NOME)` dentro dos comandos, em vez de `$NOME`, quando o valor pode ter sido renovado, e de nunca imprimir o valor. A instrução também cita `ctower secret list` para ver as entradas atuais, inclusive as criadas depois do início da sessão (#454), e entra mesmo na sessão sem nada injetado quando o ambiente está ligado a um hub (já fez pull da configuração ou tem cache de secrets).
- **Sem cache** (ambiente sem hub ou sem entrega ainda): a sessão sobe sem secrets, sem aviso.
- **Cache ilegível** (chave trocada à mão, arquivo corrompido): a sessão sobe sem secrets, com aviso no log e o alerta `secrets_unavailable` na faixa "Precisa de você". Recusar o spawn travaria o trabalho por algo que o próximo pull corrige (o hub reentrega).
- **Idade:** medida desde a última sincronização bem-sucedida com o hub (`config_pulled_at` do `ledger.db`; um pull sem mudança também prova que o cache está em dia) ou, sem pull registrado, desde a gravação do cache. Acima de `secrets_max_age_hours` (padrão 24; `0` desliga), o spawn segue com o cache e avisa no log e com o alerta `secrets_stale`; `env.info.hub_config` traz `max_age_ms` e `stale`, e a linha da configuração do ambiente na UI fica em destaque ("desatualizada: sessões novas usam os secrets do cache").

#### Mascaramento na saída e no backup do transcript

Se o agente imprimir um secret (`env`, `echo $API_TOKEN`), o valor acabaria no scrollback, na tela e no backup do transcript. O `ctowerd` troca cada ocorrência por `***NOME***` (#167). Isso reduz a exposição na UI e nos backups, mas não protege contra o próprio agente, que tem o valor no ambiente.

- **O que é mascarado:** só os **secrets** efetivamente injetados na sessão (depois de filtrar os reservados) com pelo menos 8 bytes (`ct_secrets::MIN_MASK_LEN`); valores mais curtos mascarariam texto comum. A UI do hub avisa ao cadastrar um secret menor ("valores com menos de 8 caracteres não são mascarados..."), sem impedir a gravação. Variáveis não são mascaradas.
- **Saída do PTY:** o filtro roda nos bytes lidos do PTY, antes do scrollback e do broadcast para os clientes. Trabalha em bytes (um valor pode cruzar fronteiras de UTF-8 e de leitura). Um valor partido entre leituras é reconhecido: a cauda que ainda pode ser começo de um valor fica retida até a leitura seguinte (no máximo o tamanho do maior valor − 1 bytes) e o resto sai na hora. Se nada chega em 50 ms, a cauda sai como está, para não congelar a tela (o eco de uma tecla que coincide com o começo de um secret, por exemplo); um valor impresso de uma vez chega em leituras seguidas, bem dentro desse prazo. No fim do processo, a cauda é descarregada. Se dois valores começam no mesmo ponto, vence o mais longo.
- **Backup do transcript:** a cópia em `transcripts/` passa pelo mesmo conjunto, mais a forma escapada em JSON de cada valor (o transcript é JSONL); o arquivo original do Claude não é tocado. Ao retomar uma sessão a partir do backup, o transcript restaurado traz `***NOME***` no lugar do valor.
- **Onde fica o conjunto:** só em memória no `ctowerd`, associado à sessão; nunca é gravado. Sai quando a sessão é retomada (a nova ganha o próprio) ou arquivada. Se um backup acontece sem ele (o daemon reiniciou), o conjunto é recalculado do cache atual pelo projeto da sessão; se o cache mudou nesse meio tempo, valem os valores atuais. Cache ausente ou ilegível: o backup sai sem mascaramento, com aviso no log.
- **Cache novo com a sessão no ar** (#165): quando um pull regrava o cache, o `ctowerd` soma ao conjunto de cada sessão viva os secrets atuais do projeto dela, **mantendo os anteriores** (a saída antiga ainda pode trazer o valor velho). Vale para a saída do PTY dali em diante (a cauda pendente do filtro continua valendo) e para o backup do transcript. O scrollback já emitido não é reescrito.
- **Resume:** a sessão retomada recebe os valores atuais do cache e mascara esses. Um valor injetado antes e trocado no hub depois não é mais mascarado.

##### O que a máscara não protege (#335)

A máscara age só na saída que o Control Tower mostra e grava. O agente roda antes dela, então um valor impresso na sessão (o token de uma conexão ou um secret do hub):

- **chega aberto ao contexto do modelo.** Não há como protegê-lo: a saída da ferramenta entra no contexto antes de qualquer filtro do Control Tower, e os hooks do Claude Code não reescrevem a saída de `Bash`;
- **fica aberto no arquivo de sessão do próprio Claude Code** (`~/.claude/projects/.../*.jsonl`, na máquina do ambiente). O Control Tower não altera esse arquivo: reescrevê-lo com a sessão no ar, ou depois dela, arrisca a retomada e disputa o arquivo com o Claude. Só a cópia em `transcripts/` é mascarada.

Recomendações:

- use credenciais de **escopo mínimo** (token fine-grained, só os repositórios e permissões necessários) e, quando possível, de curta duração;
- se uma credencial foi impressa numa sessão, trate-a como exposta e **troque-a** no hub (a nova vale nas sessões seguintes);
- proteja o diretório `~/.claude` do ambiente como protegeria qualquer segredo local (permissões do usuário, disco cifrado, sem backup para fora da máquina);
- peça ao agente que não imprima variáveis de credencial (`env`, `printenv`, `echo $TOKEN`): a máscara é uma rede de segurança, não uma garantia.

### Secrets e variáveis pela UI do hub

Os secrets e as variáveis são cadastrados pelo `/ws` do hub (token de UI do hub, #165). A UI só escreve secrets: nenhuma resposta nem erro carrega o valor de um, e editar é digitar um valor novo.

- **Listar:** `hub.secrets.list` devolve `status` (`entries`, `store_rev`, `recovery_configured`), `items` (`{scope, name, kind, rev, updated_at, value?}`, com `value` só para `variable`) e `delivery` (um por ambiente: `state`, `applied_rev`, `required_rev`, `projects`) e `rotate_pending` (`null` ou `{restored_at, items: [{scope, name}]}`, a lista a rotacionar na origem depois de um `cthubd secrets restore` com a chave de recuperação).
- **Dispensar a lista a rotacionar:** `hub.secrets.rotate_pending_dismiss` apaga `secrets.rotate-pending.json` e responde `{}`.
- **Gravar:** `hub.secrets.set { scope, name, kind, value }`. `scope` é `"global"` ou `{"project": "owner/repo"}` (o projeto precisa estar cadastrado no hub); `kind` é `secret` ou `variable` (trocar o tipo de uma entrada existente é permitido); o nome segue `[A-Z_][A-Z0-9_]*` e não pode ser reservado (veja "Secrets nas sessões"); secret não aceita valor vazio. Responde `{ rev }`, o `config_rev` da mudança.
- **Remover:** `hub.secrets.delete { scope, name }` responde `{ rev }`.
- **Erros:** `-32602` para parâmetro inválido, `-32020` para hub sem store de secrets, `-32021` para entrada inexistente na remoção e `-32022` para projeto não cadastrado.
- **Entrega por ambiente:** `no_key` = o ambiente nunca mandou a chave pública; `pending` = a chave mudou desde a última entrega ou o ambiente ainda não confirmou a revisão necessária; `delivered` = confirmou. A confirmação é o `since` do pull, que o ambiente só avança depois de gravar o cache de secrets: o hub o guarda em `env_key.applied_rev` (com a época) quando a chave do pull já recebeu uma entrega. A revisão necessária é o maior `rev` entre as entradas e a última remoção do escopo global, as entradas e a última remoção de cada projeto atribuído e, para projetos que têm ou já tiveram entradas, a última mudança da atribuição (inclusive removida) ou do projeto. É conservador: uma mudança de projeto sem efeito nos secrets também deixa o ambiente pendente até o próximo pull.

Na UI, a tela **Hub** tem a seção **Secrets e variáveis** (escopo global, com a entrega por ambiente), e a tela do projeto pela visão do hub abre a do projeto no botão **Secrets e variáveis**, com os globais herdados e a marca "sobrescreve o global" quando o projeto tem o mesmo nome.

### Secrets e conexões

Uma conexão pode apontar para um secret do hub pelo nome (`credential: { kind: "secret", name }`, "Conexões", acima). Quem resolve o valor depende do tipo:

- **GitHub no hub:** o `ct-gh` do hub lê o secret do store do hub no escopo do projeto; a entrada do projeto (`owner/repo`) sobrepõe a global (#275).
- **No ambiente** (Jira, GitLab e GitHub): o resolvedor lê o valor do cache de secrets do ambiente (`secrets-cache.age`), pelas mesmas regras, no projeto em uso (#274). O prefixo `{{jira}}`/`{{glab}}` da sessão leva `$(ctower secret get NOME)`, que lê o valor atual no projeto da sessão.
- **Jira e GitLab no hub:** o hub não resolve o token deles; só monta o prefixo com o `ctower secret get NOME`, que roda no ambiente.

Para uma conexão que vários projetos usam, grave o secret como **global**. No ambiente, o token resolvido entra no mascaramento das sessões do projeto.

### Chave de recuperação

A chave de recuperação (#169) abre o store de secrets se a máquina do hub for perdida. A chave privada fica fora da máquina, no gerenciador de senhas do usuário (qualquer um, sem integração); o hub guarda só a pública. A senha mestra do gerenciador e o recovery dele não podem depender só desta máquina: teste o acesso ao gerenciador pelo celular.

- **Gerar:** `hub.recovery.generate` cria uma identidade age e devolve `{ private_key, public_key, status }`. A `private_key` (`AGE-SECRET-KEY-1...`) só sai nesta resposta; a pública fica pendente em `secrets.recovery.pending.pub` (`0600`). Gerar de novo troca a pendente. Com uma chave já configurada, gerar inicia uma troca: a atual vale até a nova ser verificada.
- **Verificar:** `hub.recovery.verify { key }` recebe a chave colada. Se a pública dela é a pendente, o hub cifra o conteúdo atual do store para hub + chave colada e decifra em memória (ida e volta), regrava `secrets.age` para os dois destinatários, confere que o arquivo gravado abre com a chave colada e só então promove a pendente a `secrets.recovery.pub`. Com a promoção, o store regravado vira o snapshot mais recente e os snapshots antigos são recifrados para hub + recuperação (mesmo nome e mtime). Se a pública é a já configurada, é a reverificação periódica: confere que o snapshot de secrets mais recente (ou o `secrets.age`, sem snapshot) abre com ela; se não abre, regrava o store, tira um snapshot, recifra os antigos e confere de novo. A chave colada nunca é gravada nem aparece em log ou erro. Responde o `status`.
- **Data da verificação:** `secrets.recovery.verified` (`0600`), JSON `{verified_at, recipient}`; a pública amarra a data à chave, então uma troca começa sem data. `recovery_reverify_days` (padrão 90; `0` desliga) define o lembrete `recovery_reverify_due` em `hub.status`; uma pública posta à mão, nunca verificada, já entra vencida.
- **Estado:** `hub.recovery.status` devolve `configured`, `public_key`, `pending`, `pending_public_key`, `last_verified_at`, `reverify_days`, `next_verify_at` e `reverify_due`.
- **Erros:** `-32602` para chave ausente ou que não é uma identidade age, `-32020` para hub sem store de secrets, `-32023` para verificar sem ter gerado e `-32024` para "a chave não confere" (nada muda).
- **Restaurar** sem o hub: `age -d -i <arquivo com a chave privada> secrets-<AAAAMMDDTHHMMSSZ>.age` (o snapshot mais recente na pasta sincronizada, ou o `secrets.age`) mostra o JSON do store.

Na UI, a tela **Hub** tem a seção **Chave de recuperação**: o estado, o botão para gerar (mostra a chave uma vez, com **Copiar**), o campo para colar e verificar e **Verificar de novo** para o lembrete periódico.

### Snapshots de secrets

O store mestre vive na máquina do hub; perder a máquina leva o store junto. Como o `secrets.age` é cifrado para a chave do hub e para a de recuperação, as cópias dele podem ir para uma pasta sincronizada sem expor nada (#168).

- **Destino:** `secrets_snapshot_dir` no `config.toml` do hub; vazio = o mesmo `backup_dir` em vigor dos snapshots do `hub.db` (o da pasta escolhida na tela **Hub**, gravado no `backup.json`, senão o do `config.toml`), então um destino só leva os dois para fora da máquina. Trocar a pasta pela UI muda também o destino dos snapshots de secrets na hora, com um snapshot já no destino novo; com `secrets_snapshot_dir` preenchido, ele não acompanha. Os nomes não se confundem (`hub-*.db` e `secrets-*.age`) e cada um tem a sua rotação. Exemplos:

  ```toml
  # WSL: OneDrive do Windows
  backup_dir = "/mnt/c/Users/<usuario>/OneDrive/cthub"
  # Mac: iCloud Drive ou OneDrive
  backup_dir = "~/Library/Mobile Documents/com~apple~CloudDocs/cthub"
  backup_dir = "~/Library/CloudStorage/OneDrive-Pessoal/cthub"
  # ou só os secrets num lugar diferente do hub.db:
  secrets_snapshot_dir = "/mnt/c/Users/<usuario>/OneDrive/cthub-secrets"
  ```

- **Quando:** logo depois de cada `hub.secrets.set`/`delete` bem-sucedido (e da promoção da chave de recuperação), uma cópia byte a byte do `secrets.age` como `secrets-<AAAAMMDDTHHMMSSZ>.age` (UTC; `-2`, `-3` no mesmo segundo), `0600`, com escrita atômica. Uma falha no destino nunca desfaz nem falha a alteração: ela fica no store local e vira aviso.
- **Rotação:** ficam os 20 mais recentes e, além deles, o mais recente de cada dia (UTC) dos últimos 30 dias. Só arquivos `secrets-*.age` são apagados.
- **Conferência:** no start e a cada hora, o hub confere se o destino está acessível e gravável e se o snapshot mais recente tem o mesmo SHA-256 do `secrets.age`; se o destino responde e não bate, tira um snapshot na hora (é o que normaliza depois de uma falha). Avisos em `hub.status` (e na faixa **Precisa de você**): `secrets_snapshot_unreachable` (destino inacessível ou última cópia falhou), `secrets_snapshot_stale` (o mais recente não corresponde ao store) e `secrets_snapshot_same_device` (destino no mesmo disco do store; aponte para a pasta sincronizada ou configure um destino remoto: como no `hub.db`, o aviso some enquanto o último envio remoto, que leva a cópia do `secrets.age`, deu certo há menos de 2 × `backup_interval_hours`).
- **Abrir em outra máquina:** um snapshot copiado abre só com a chave de recuperação, com `cthubd secrets restore` (abaixo) ou, só para ler, `age -d -i <arquivo com a chave privada> secrets-<...>.age`. Snapshots tirados antes da recuperação configurada são recifrados quando a chave é verificada.
- **Histórico da pasta sincronizada:** o OneDrive (e o iCloud) guarda versões antigas e a lixeira por um tempo. Um snapshot apagado pela rotação, ou recifrado pelo `rotate-keys`, pode continuar lá na versão anterior, aberto pelas chaves da época. Depois de uma rotação por suspeita de vazamento, apague também o histórico de versões e a lixeira da pasta.

### Restaurar e rotacionar as chaves dos secrets

Dois subcomandos do `cthubd` (#170; a issue escrevia `cthub`, mas o binário é o `cthubd`), os dois **com o serviço parado**: recusam, com a mesma mensagem do `cthubd restore`, se houver algo escutando na porta do hub. O destino dos snapshots é o `secrets_snapshot_dir` do config (vazio = o `backup_dir` em vigor, o do `backup.json` se houver).

**`cthubd secrets restore <arquivo> [--identity <arquivo>] [--yes]`** restaura o store de um snapshot (`secrets-*.age`):

1. Abre o arquivo com a `secrets.key` desta máquina, se ela existir e abrir. Senão, usa a chave de recuperação, lida do arquivo de `--identity` ou colada no terminal (sem eco; fora de um terminal, lê uma linha do stdin). Uma chave errada não muda nada e não aparece na mensagem de erro.
2. Lista escopo, nome e tipo de cada entrada (**nunca valores**) e pede confirmação (`s/N`; `--yes` pula). Sem confirmar, sai com `2` e nada muda.
3. Grava o snapshot como o novo `secrets.age` (escrita atômica). O store anterior, se havia, fica como `secrets.age.pre-restore-<AAAAMMDD-HHMM>` (`0600`).
   - **Aberto com a chave do hub:** recifra para o hub e para a recuperação atual (se configurada). A lista a rotacionar não muda.
   - **Aberto com a chave de recuperação:** a chave foi exposta ao ser colada numa máquina nova, então o hub gera uma `secrets.key` nova (a anterior, se havia, por exemplo de um `serve` que subiu antes, fica como `secrets.key.pre-restore-<...>`) e recifra **só** para ela. Apaga `secrets.recovery.pub`, `secrets.recovery.pending.pub` e `secrets.recovery.verified`: a tela **Hub** volta a mostrar "recuperação não configurada" e pede uma chave nova pelo fluxo de [Chave de recuperação](#chave-de-recuperação). Grava `secrets.rotate-pending.json` (`0600`) com `{restored_at, items: [{scope, name}]}` dos `secret` (sem valores, sem as variáveis).
4. Nos dois casos, o `config_rev` do `hub.db` passa do maior `rev` do store restaurado e sobe mais um (um `hub.db` novo começa em 0). Assim, cada ambiente recebe os secrets de novo no próximo pull. Também sai um snapshot do store restaurado no destino configurado.

A lista vem em `hub.secrets.list` (`rotate_pending`) e vira o aviso `secrets_rotate_pending` em `hub.status` (e na faixa **Precisa de você**). A seção **Secrets e variáveis** da tela **Hub** mostra **Secrets a rotacionar na origem**, com o botão **Já rotacionei** (`hub.secrets.rotate_pending_dismiss`, que apaga o arquivo).

**`cthubd secrets rotate-keys [--hub] [--recovery]`** (sem flags, as duas):

- `--hub`: gera uma `secrets.key` nova, recifra o `secrets.age` para ela e para a recuperação **configurada** e recifra cada snapshot do destino (aberto com a chave antiga ou a nova), com o mesmo nome e mtime. Os snapshots que nenhuma das duas abre, ou que não deu para recifrar, são **apagados** (a contagem sai no terminal). Depois sai um snapshot do store recifrado. A chave antiga só some do disco depois que tudo deu certo. Numa falha no meio, ela fica em `secrets.key.old`, e o erro diz o que faltou. A troca é segura contra queda: o store é gravado primeiro para a antiga e a nova juntas (`secrets.key.new`), depois a chave é trocada e o store regravado só para a nova. O `config_rev` não muda, porque os valores são os mesmos e a entrega aos ambientes usa a chave de cada ambiente.
- `--recovery`: gera uma chave de recuperação nova e imprime a privada **uma vez** no terminal, para guardar no gerenciador de senhas. A pública fica **pendente** (`secrets.recovery.pending.pub`). A atual continua valendo até você colar a nova na tela **Hub** e ela ser verificada, como no fluxo normal da [Chave de recuperação](#chave-de-recuperação). Só então o store e os snapshots são recifrados para a nova, e a antiga deixa de abri-los. Por isso, com as duas flags, o `--hub` recifra para a recuperação atual, e não para a pendente.

Cópias fora do destino (histórico de versões da pasta sincronizada, cópias à mão, `secrets.age.pre-restore-*` e `secrets.key.pre-restore-*`) não são tocadas e continuam abrindo com as chaves da época.

**`cthubd secrets list [--env <nome>]`** lista escopo, nome e tipo das entradas, nunca valores. Com `--env`, mostra só o que o hub entrega a esse ambiente: as globais e as dos projetos atribuídos a ele. Só lê o store e o `hub.db`, então funciona com o serviço no ar.

`env.info.hub_config` traz `linked` (há `hub_url` e `hub.token`), `config_rev` local, `pulled_at` e `age_ms` (idade do cache), `max_age_ms` e `stale` (limite `secrets_max_age_hours` e se ele passou), `last_error`, `failures` e `legacy_hub`.

### Plano das contas (`hub.plan.accounts`)

Cada ambiente informa, no envio, a conta do Claude Code (`claude auth status`), a saúde do statusline e a leitura mais recente das janelas do plano (docs/ambiente.md, "Uso do plano"). O hub agrupa os ambientes pela conta (`orgId` com `email`): vários ambientes na mesma conta viram uma conta só, e a leitura mais recente de qualquer um deles vale para todos. Contas diferentes nunca se misturam; ambiente sem login fica em `unknown`, fora dos agregados. Ambiente com login por token (`CLAUDE_CODE_OAUTH_TOKEN`) informa a conta declarada em `CTOWER_CLAUDE_ORG_ID` e `CTOWER_CLAUDE_EMAIL` (docs/ambiente.md). `hub.plan.accounts` aplica a regra do reset no relógio do hub. Na UI web, a resposta não traz e-mail nem organização.

### Recursos das máquinas (`HubEnv.resources` e `hub.resources.get`, #379)

Cada ambiente envia ao hub, no `/sync/push`, um retrato compacto dos recursos da máquina (`resources`, tipo `ResourcesSnapshot`): `machine` (o mesmo `MachineResources` do `env.resources`: SO, CPU, memória, swap e os volumes com os papéis), `ct_usage` (o disco ocupado pelo Control Tower, da última medição do ambiente, ou `null` antes da primeira) e `collected_at` (relógio do ambiente). Os processos das sessões não vão; para eles, `env.resources` pelo `hub.env.call`. O retrato vai no primeiro envio depois do boot e depois a cada `[resources].report_interval_minutes` do ambiente (padrão 5; `0` desliga), não em todo envio; se o retrato enviado ainda não tinha `ct_usage`, o próximo vai assim que a primeira medição do disco termina. Envio sem o campo mantém o último retrato.

O hub guarda o último retrato de cada ambiente (`env.resources` e `env.resources_reported_at` no `hub.db`, migração 51) e o devolve em `HubEnv.resources` (`hub.envs.list` e `hub.dashboard.get`, também na web), tipo `HubEnvResources { machine, ct_usage, collected_at, reported_at }`. `reported_at` é quando o hub recebeu, no relógio do hub: a idade do retrato não depende do relógio do ambiente. Ambiente que nunca enviou (de versão anterior, ou com o envio desligado) vem sem o campo. Os sinais de saúde e a tabela consolidada leem esse retrato, sem chamar os ambientes.

`hub.resources.get` (hub 1.32, também na web, sem parâmetros) devolve o `MachineResources` da máquina do `cthubd`, lido na hora. Os volumes trazem os papéis `config` (pasta de configuração do hub), `data` (pasta de dados, com o `hub.db`), `docs` (o `docs_dir`, se configurado) e `root`, sem repetir o ponto de montagem.

Na UI (#382), **Hub › Recursos** mostra essa máquina com os mesmos cartões da seção Recursos do ambiente (Sistema, CPU, Memória e Discos) e relê o `hub.resources.get` a cada 5 s enquanto está na tela; também na web. **Manutenção › Visão geral** tem a tabela **Recursos**: uma linha por ambiente (pelo `HubEnv.resources`, sem chamar os ambientes) e uma para o hub, com o disco livre do volume dos worktrees (no hub, o do `hub.db`), a memória usada, o load e a idade do retrato, com os tons de aviso e de crítico. Sem hub conectado, a tabela mostra só os ambientes conectados direto, lendo o `env.resources` de cada um.

### Orçamento do piloto automático (`hub.autopilot.policy.*`)

Hub 1.14 (#180, épico #178). Uma política por conta do Claude Code diz se uma sessão **autônoma** nova pode começar agora. A cota é da conta, então a política limita até onde as sessões autônomas podem levar o uso da conta, não quanto elas gastam; ela só barra o início de issues novas, nunca interrompe a que está rodando. **Conta sem política = piloto automático desligado.** Edita-se no app desktop em **Hub › Piloto automático › Orçamento do plano**, com a prévia "agora pode usar até X%" (a seção não existe na web, que só vê a conta anonimizada).

- **Faixas de horário:** dias da semana (0 = segunda … 6 = domingo), início e fim em minutos do dia, no fuso da política (deslocamento fixo do UTC, sem horário de verão). Fim menor que o início atravessa a meia-noite e pertence ao dia do início; fim 1440 = 24:00. Cada faixa é fechada ou tem um teto da janela de 5h. Faixas sobrepostas: vale a primeira da lista; fora de todas conta como fechado.
- **Dias úteis:** os dias com uma faixa marcada como dia útil. No padrão, só o horário comercial é marcado.
- **Corte de início:** num dia útil, do corte até o início da primeira faixa de dia útil que começa depois dele, nenhuma sessão nova inicia (no padrão, das 04:00 às 08:00).
- **Limite da semanal:** `min(T, 100 − R × d, ritmo)`, com `d` os dias úteis cuja faixa de dia útil ainda não terminou até o reset e `W` os dias úteis da semana do reset (`resets_at − 7 dias` até `resets_at`). O **ritmo** é a trajetória esperada da semana: `R × (W − d) + max(0, T − R × W) × p`, onde `p` é a proporção das horas elegíveis (faixa aberta, fora do corte) da semana já passadas, contando a faixa atual até o fim. A reserva dos dias úteis já vencidos libera a parte da pessoa; a parte autônoma (`T − R × W`) cresce com as horas elegíveis, em vez de ir toda na primeira noite. No fim da semana o limite chega a T.
- **Leitura:** vale a mais recente da conta (de qualquer ambiente). Janela renovada (`agora >= resets_at`) conta como 0% na avaliação: ela renovou, o uso só cresce a partir daí e a próxima sessão traz a leitura nova (é o que destrava a noite depois do reset da 5h, sem ninguém usando o Claude Code). A regra de exibição não muda: a UI continua sem mostrar o percentual antigo ("renovada · sem leitura nova"). O próximo reset da semanal é estimado somando semanas ao último conhecido. Janela sem nenhuma leitura bloqueia a avaliação (`no_reading`), mas o agendador pode iniciar uma **sessão sonda** (veja "Agendador do piloto automático"): as leituras só vêm do statusline de uma sessão, então um ambiente autônomo sozinho na conta nunca teria a primeira.
- **Resumo da manhã** (`digest_at_min`, hub 1.20, #185): o horário do resumo, em minutos do dia no fuso da política. Política salva antes, sem o campo, vale 09:00; `null` desliga o resumo. Edita-se no mesmo formulário ("Resumo da manhã (dias úteis)"; vazio desliga). Veja "Painel do piloto e resumo da manhã" abaixo.
- **Padrão:** seg–sex 08:00–18:00 fechado (dia útil); seg–sex 00:00–08:00 e 18:00–24:00 com 5h até 60%; sáb–dom com 5h até 95%; T = 80%, R = 12%, corte às 04:00, resumo às 09:00, GMT-3.

Métodos (só no `/ws` do desktop; `account` é a chave de `hub.plan.accounts`):

- `hub.autopilot.policy.get { account }` → `{ account, policy, default, decision }`: `policy` nula = desligado; `decision` é a avaliação agora (`BudgetDecision`).
- `hub.autopilot.policy.set { account, policy }`: grava (validada) e devolve o mesmo formato; `policy: null` desliga.
- `hub.autopilot.policy.preview { account, policy }` → `BudgetDecision` da política sem gravar.

`BudgetDecision` traz `can_start`, `reasons` (`band_closed`, `no_band`, `after_cutoff`, `five_hour_over_cap`, `weekly_over_limit`, `no_reading`), a faixa atual e o teto da 5h, o uso considerado das duas janelas (0 na renovada), `weekly` (reset, `W`, `d`, limite da reserva, ritmo e o limite efetivo) e `next_open_at` (quando o **horário** volta a permitir iniciar; `now` se já permite). `next_open_at` olha só faixas e corte, não o uso: bloqueada só pela semanal, ele fica `now`, e quando a semanal renova está em `weekly.resets_at`. No código, o agendador chama `cthubd::autopilot::account_decision(hub, account, now)` (`None` = conta sem política) e a regra pura é `ct_core::plan::budget::evaluate(policy, plan_view, now)`.

### Agendador do piloto automático (`hub.autopilot.*`)

Hub 1.19 e ambiente 2.20 (#183, épico #178). O laço roda **dentro do `cthubd`**, como tarefa em segundo plano: não depende do app nem da PWA abertos. A UI só configura (política, modo autônomo, modelo), observa e pausa. Roda 20 s depois de o hub subir, a cada minuto e logo depois de cada push de ambiente que traz leitura do plano.

A cada ciclo (decisão pura em `cthubd::autopilot::plan::decide`, efeitos em `cthubd::autopilot::runner::tick`):

1. **Estacionadas:** retoma as sessões estacionadas cujo reset já passou (veja abaixo).
2. **Sessão autônoma ociosa:** a sessão **autônoma** ociosa (`idle`) de um ambiente autônomo online é encerrada pelo canal reverso (`session.kill`, o mesmo "Encerrar" da UI: a sessão fica `exited` e dá para retomá-la como qualquer encerrada), liberando a vaga do ambiente no ciclo seguinte (quando o ambiente sincroniza):
   - **com PR:** a issue já tem PR mesclado (está em `em_revisao` ou `concluido`), ou tem PR aberto contra outra base que não a branch de integração do projeto, e a sessão está ociosa há 5 minutos ou mais (evento `ended` com `reason = pr_aberto`). Desde a #184, o PR aberto **contra a branch de integração** não encerra a sessão: o hub dirige o fechamento (veja "Fechamento autônomo da issue" abaixo). Com um ambiente anterior à 2.22, vale o comportamento anterior (encerra com o PR só aberto);
   - **sem PR:** ociosa há `idle_timeout_min` minutos ou mais (padrão 30; 0 desliga; `hub.autopilot.set`), desde que a conta do ambiente **não** esteja com a janela de 5h ou a semanal esgotada: aí a sessão parou pelo limite e estaciona no passo 3 (evento `ended` com `reason = sessao_ociosa`).

   Autônoma = iniciada pelo agendador (evento `started` com o `session_id`) ou iniciada depois de um início autônomo da issue no mesmo ambiente (evento `autonomy_session` do ambiente, que também cobre a retomada e o início autônomo feito à mão). Ociosa desde = o `Stop` do Claude Code (o último `session_state` para `idle` da sessão; sem ele no hub, o `last_event_at`). O aviso de espera que o Claude Code manda depois do `Stop` (hook `Notification`) avança o `last_event_at` mas não é atividade: não adia o encerramento, e não volta a issue `em_revisao` para `aguardando_voce`. A sessão **estacionada nunca é encerrada**, e a que já terminou a issue (com PR) não estaciona: não há o que continuar. Pausado, o agendador continua encerrando (a pausa só segura os inícios). Um encerramento que o ambiente ainda não sincronizou (ou que falhou, evento `end_failed`) não é repetido por 10 minutos.
3. **Limite real do plano:** numa conta com política e com a janela de 5h ou a semanal em 100% (ou mais) antes do reset, as sessões **ociosas** (`idle`) dos ambientes autônomos dessa conta são estacionadas até o `resets_at` da janela esgotada (a de reset mais tarde, se as duas), mais 1 minuto de folga. Enquanto há sessão estacionada na conta, nenhuma sessão nova começa nela: a estacionada é retomada antes de qualquer outra.
4. **Inícios:** só se o piloto não está pausado. Para cada projeto com o modo autônomo ligado, na **ordem dos projetos do hub** (`project.rank`, a mesma de Hub › Projetos e do ranking), confere nesta ordem: ambiente do modo online; conta do Claude Code do ambiente conhecida (pela leitura do plano); conta com política (sem política = piloto desligado nela); nenhuma sessão estacionada na conta; a política permite iniciar agora (`BudgetDecision.can_start`, ou a sonda abaixo); branch de integração sem conflito nem erro (`autonomy_report.state` diferente de `conflict` e de `error`); vaga no ambiente (padrão: **uma sessão autônoma por vez em cada ambiente**, `hub.autopilot.set`); vaga no limite de trabalho em andamento do projeto (#126). Uma conta inicia no máximo uma sessão por ciclo (a decisão do orçamento é de antes do início; o ciclo seguinte reavalia).
   - **Sonda sem leitura:** quando a política recusa **só** por falta de leitura (`no_reading`; faixa, corte e o uso das janelas com leitura permitem) e a conta não tem nenhuma sessão viva nos ambientes autônomos dela (contando os inícios ainda não sincronizados), o agendador inicia uma sessão mesmo assim: o statusline dela traz a primeira leitura, e o ciclo seguinte já avalia com ela. No máximo uma sonda por conta: com uma sessão viva, a conta espera a leitura dela (`refused` com `budget:no_reading`). O resto da política vale igual (pausa, faixa fechada, corte, conflito, vaga, limite de trabalho em andamento). O evento `started` da sonda traz `reason = sem_leitura_sonda`, e `hub.autopilot.status` marca o projeto com `probe: true`.
   - **Erro na branch de integração:** com `autonomy_report.state = error` (ex.: o push de `wip/autonoma` recusado com 403), nenhuma issue do projeto começa (`refused` com `autonomy_error`, uma vez por mudança de motivo). O relato só muda quando o ambiente do modo alinha de novo: na próxima aplicação da configuração do projeto, num `autonomy.align { owner, repo }` pelo canal (`hub.env.call`) ou num início autônomo feito à mão. Corrija a causa (ex.: a permissão de push do token) e alinhe; o relato `ok` libera o agendador.
5. **Item:** o primeiro elegível do projeto, por prioridade, depois pela ordem do item na classe e pelo número. Elegível = issue (não épico) no espelho, em `backlog`, com o rótulo de aprovação do projeto (rótulo desligado = nenhum item aprovado), com prioridade, com modelo (#182) e sem sessão viva em nenhum ambiente.
6. **Início:** `session.start { owner, repo, gh_number, title, autonomous: true }` (o `title` do espelho do hub) pelo canal reverso, no ambiente do modo, pelo mesmo `call_env` do `hub.env.call`: o hub completa o modelo e o esforço da issue e recusa no limite de trabalho em andamento. **Sem `prompt`** (o ambiente monta o prompt autônomo, #191) e **nunca** com `override_approval`. Um início que o ambiente ainda não sincronizou conta como sessão viva por 10 minutos, para o ciclo seguinte não iniciar outra no mesmo ambiente.

O agendador **só encerra a sessão autônoma** do passo 2 e do fechamento autônomo (abaixo): nunca por orçamento, nem por faixa, nem por corte de início, nem pela pausa, e nunca uma sessão estacionada ou que não é autônoma. Por esses motivos, só deixa de iniciar issues novas.

**Fechamento autônomo da issue (#184, hub 1.23 e ambiente 2.22):** para cada sessão autônoma ociosa de um ambiente autônomo cuja issue tem PR aberto no `pr_cache` do hub com `base` = a branch de integração do projeto (`wip/autonoma`), o hub fecha o ciclo pelos checks (#129) e pelas reviews (#130) do espelho, sem ação humana:

1. **CI pendente**, ou checks ainda não lidos para o head atual do PR (o `head_sha` dos checks diferente do do PR): espera. Não encerra a sessão, nem depois do prazo de ociosidade.
2. **Falha** (todos os checks concluídos e algum falhou) num head ainda não enviado: o hub manda ao agente, por `session.continue { session_id, text }`, o pedido de correção: a instrução fixa ("corrija, faça push e responda nas threads; use `pr_feedback` e `pr_check_log`; não mescle ainda") seguida do texto de `ct_ledger::pr_feedback_text`, com os dados de terceiros entre `<<<DADOS>>>` e `<<<FIM DOS DADOS>>>`, **sem os logs** (o agente lê com `pr_check_log`) e **sem os corpos de comentários externos**. Conta uma tentativa por head. Evento `feedback_sent` (`reason = ci_falhou`, com o head e "tentativa N de M").
3. **Thread não resolvida ou review que pede mudanças de colaborador** (`OWNER`, `MEMBER` ou `COLLABORATOR`) ainda não enviada: o mesmo pedido, sem contar tentativa (`feedback_sent` com `reason = review`). O de autor externo não é enviado e não segura o merge.
4. **CI verde** (todos os checks concluídos, sem falha) **sem pendência de colaborador** e com as reviews lidas para a versão atual do PR (`read_at_updated` = `updated_at`): o hub pede o merge uma vez por head: "CI verde no PR #N. Mescle o PR #N na <branch> com `gh pr merge N --rebase` e encerre". Evento `merge_requested` (`reason = ci_verde`). **Sem nenhum check** (repositório sem CI), o head conta como verde 10 minutos depois de o hub vê-lo lido (`NO_CHECKS_GREEN_MS`): dá tempo ao Actions de registrar os checks do push.
5. **Depois do merge**, o PR sai de aberto, a issue vai para `em_revisao` (`AutonomyPrMerged`) e a regra `pr_aberto` encerra a sessão.
6. **Tentativas esgotadas:** uma falha num head novo depois de `max_ci_attempts` tentativas (padrão 3; 0 = bloqueia na primeira falha; de 0 a 10) encerra a sessão (`session.kill`), põe a issue em `bloqueado` com o motivo (pelo mesmo caminho da mudança manual de status: um `status_set_manual` com o `hub_id`, que o `recompute_status` mantém até o próximo gatilho, como a pessoa retomar a sessão) e grava o evento `blocked` (`reason = ci_tentativas_esgotadas`). O agendador já pula issue fora do `backlog` e segue para a próxima.
7. **Sem progresso:** ociosa com nada novo a enviar (a falha já enviada sem correção, review de colaborador já enviada e ainda pendente, ou o merge pedido e não feito) por `idle_timeout_min` desde o último envio (0 desliga): bloqueia do mesmo jeito (`reason = sem_progresso`). Assim a vaga do ambiente nunca fica presa.

O estado de cada work item fica na tabela `autopilot_close` (migração 41): tentativas, o head lido e quando, o último head com a falha enviada, as threads de colaborador já enviadas, o head com o merge pedido e o último envio. Ele sai quando a issue é bloqueada: de volta ao backlog, as tentativas recomeçam. Conta com a janela esgotada: a sessão estaciona (passo 3) em vez de receber o pedido.

**Aguardando você (#184):** a sessão autônoma viva (rodando ou ociosa) cujo work item está em `aguardando_voce` (pedido de atenção: o hook `Notification` ou um pedido de permissão) há `waiting_timeout_min` minutos (padrão 20; 0 desliga; desde o último evento de status para `aguardando_voce`, nunca antes do início da sessão) é encerrada e a issue fica `bloqueado` com o motivo "sessão autônoma parada aguardando você há mais de X min" (evento `blocked` com `reason = aguardando_voce`). A sessão estacionada pelo limite do plano nunca entra nessa regra, nem a de uma conta com a janela esgotada (essa estaciona). Como o aviso de espera do Claude Code depois do `Stop` põe a issue sem PR em `aguardando_voce`, a sessão autônoma ociosa sem PR costuma bloquear por aqui (20 min) antes do `sessao_ociosa` (30 min).

**Versão do ambiente:** o hub pergunta o `protocol` do ambiente (`env.info`, pelo canal) no ciclo em que há algo a fechar nele. Só manda feedback ou merge a um ambiente 2.22 ou mais novo. Sem resposta, espera o ciclo seguinte. Com um ambiente antigo, cai no comportamento anterior (encerra como `pr_aberto`) e grava uma vez o `refused` com `reason = env_outdated` no escopo `env:<env_id>`.

**Trava de merge:** a sessão autônoma recebe `CTOWER_AUTONOMY_BRANCH` (a branch de integração, do evento `autonomy_session` do work item; vale também na retomada e nas sessões seguintes da issue). Com ela, o guarda-corpo do `ctower hook` só deixa `gh pr merge` em PR cuja base é essa branch, com ou sem número: sem número, a base vem do `gh pr view` da branch atual, o mesmo PR que o `gh pr merge` usaria. Base desconhecida (sem rede, `gh` sem resposta em 5 s) bloqueia. O merge por `gh api` (`.../merge` com escrita, ou a mutação GraphQL `mergePullRequest` ou `enablePullRequestAutoMerge`) é bloqueado em qualquer sessão. E o hub só pede merge do PR com base na branch de integração.

**Retomada da sessão estacionada:** depois do reset, com o ambiente online, a sessão viva recebe `session.continue { session_id }` (ambiente 2.20): o ambiente escreve no PTY um texto fixo ("O limite do plano renovou. Continue a issue de onde parou, sem perguntar.") e Enter, e grava o evento `session_continued`. É só texto fixo, nunca entrada livre, por isso está na lista do canal. Sessão que encerrou nesse meio-tempo é retomada com `session.resume { session_id, prompt }` (o mesmo texto). Se a leitura nova mostra outra janela esgotada, a sessão estaciona de novo até o reset dela. Sessão que sumiu, foi arquivada ou voltou a rodar antes do reset sai do estacionamento (`unparked`). Pausado, o agendador ainda estaciona e retoma: a sessão em andamento termina a issue.

**Pausa:** `hub.autopilot.pause` e `hub.autopilot.resume` suspendem e retomam o agendador na hora (o estado fica no `hub.db` e sobrevive a reinícios); a sessão em andamento continua. Devolvem `AutopilotSettings { paused, paused_at, max_sessions_per_env, idle_timeout_min, max_ci_attempts, waiting_timeout_min }` (`idle_timeout_min` no hub com a migração 38; os dois últimos com a migração 41, hub 1.23).

**Análise de dependências (#215, hub 1.25 e ambiente 2.24):** o hub guarda as dependências entre as issues da fila do piloto (migração 43), sem relação nativa no rastreador nem passar pelo gestor, e uma **sessão de análise** por projeto as mantém durante a janela da rodada.

- **Janela da rodada:** a faixa atual da política da conta do ambiente permite iniciar (nem `band_closed` nem `no_band`). O corte de início, o teto da 5h e a semanal não fecham a janela: só impedem inícios. Fora dela, nada de análise.
- **Planejamento inicial:** com a janela aberta, o orçamento permitindo um início (ou a sonda) e issues elegíveis na fila, o agendador inicia a sessão de análise **antes de qualquer implementação no projeto**: `session.start_project { owner, repo, prompt, analysis: true }` no ambiente do modo. É uma sessão do projeto (work item #0, no clone principal, sem branch), com o prompt que o **hub** renderiza do template `session_templates.analysis` do projeto (vazio = `DEFAULT_ANALYSIS_TEMPLATE`; variáveis `{{owner}} {{repo}} {{integration_branch}} {{issues}} {{in_progress}} {{dependencies}} {{tracker_hint}}`), editado em **Configurações do projeto › Modo autônomo**. Ela lê as issues no rastreador e o código na branch de integração (sem trocar de branch), não implementa nada e não altera issues. A sessão de análise **não ocupa a vaga** do ambiente (`max_sessions_per_env`), mas conta como o início da conta no ciclo e no orçamento dela. Enquanto o planejamento não termina, o projeto fica bloqueado (`blocked = analysis`).
- **Gravação:** a sessão grava pela ferramenta MCP `autopilot_set_dependencies { items: [{ number, blocked_by: [{ number, reason }] }], order? }`, que o ambiente repassa ao hub (`POST /agent/v1/autopilot/dependencies`, token de agente). Só a sessão da rodada aberta, no ambiente do modo, grava. Para cada issue informada, as arestas de análise dela são substituídas; a ordem sugerida aparece no painel (a fila continua pela prioridade). As dependências **valem na hora**, sem aprovação. Evento `analysis_done`.
- **Mudanças durante a janela:** cada issue elegível tem uma impressão digital (título, `updated_at` do rastreador, prioridade e rótulos). Issue nova ou com impressão diferente da analisada fica fora da fila (`analysis_pending`), e o hub acorda a sessão ociosa por `session.continue { session_id, text }` com a lista (no máximo 50 por vez; nunca com a conta na janela esgotada). As já analisadas seguem normalmente. Evento `analysis_started` com `reason = reanalise`.
- **Fim da janela:** o agendador encerra a sessão de análise (`session.kill`) e fecha a rodada (`analysis_ended`). As implementações em andamento continuam. Na janela seguinte, uma nova sessão parte das dependências gravadas (vão no prompt).
- **Falha:** a sessão que some, não aparece no ambiente em 10 minutos ou fica ociosa 30 minutos com a reanálise pendente falha (`analysis_failed`, a parada é encerrada); outra inicia 15 minutos depois. Sem planejamento concluído, o projeto segue bloqueado.
- **Regra na fila:** issue com bloqueante que não está **pronto** fica fora com `skip = blocked_by` e os números (`QueueItem.blocked_by`). Pronto = PR mesclado na branch de integração (`pr_cache`, `base` = a branch, `state = merged`), ou work item `concluido`, ou issue fechada. Bloqueante fora do espelho do projeto (outro projeto, inexistente) mantém o bloqueio e vira o aviso `dependency_unknown`. As issues de um ciclo (entre bloqueantes não prontos) ficam fora com `dependency_cycle`, e o evento `dependency_cycle` é gravado. A fila segue para a próxima elegível.
- **Correção manual:** no painel do piloto, cada aresta tem **remover** (e a removida, **restaurar**), e o formulário **Adicionar dependência** cria uma. `hub.autopilot.deps.set { owner, repo, number, blocker, action: add|remove|reset, reason? }` → `{ dependencies }` (também na web). Adicionar grava uma aresta manual; remover grava uma lápide manual; restaurar apaga a correção. A análise seguinte nunca passa por cima de uma correção manual. Evento `dependency_edited`.
- **Ambiente anterior à 2.24:** sem análise e sem o gate dela; só as arestas já gravadas valem, e o aviso `analysis_unsupported` sai uma vez no escopo `analysis:<env_id>`. O hub lê o protocolo pelo `env.info` dos ambientes dos projetos autônomos a cada ciclo; sem resposta, o projeto espera.

**Eventos** (tabela `autopilot_event`, migração 36; guardados por 90 dias), para o painel e o resumo da manhã (#185). Cada um traz `at`, `kind`, `scope`, `reason` (código estável), `message` (pt-BR, sem nada da conversa do agente) e o contexto (`account_key`, `env_id`, `owner`, `repo`, `gh_number`, `session_id`):

| `kind` | Quando | `scope` | `reason` |
|---|---|---|---|
| `started` | sessão iniciada (com o `session_id` devolvido) | `project:<owner/repo>` | — (`sem_leitura_sonda` na sonda) |
| `start_failed` | o hub ou o ambiente recusou o início | `item:<owner/repo#n>` | `conflict` (-32050), `wip_limit` (-32051), `approval_required` (-32052), `env_offline`, `timeout`, `invalid_params` (ambiente < 2.19), `env_error` |
| `refused` | o projeto ou a conta não pode iniciar agora | `project:<owner/repo>` ou `account:<chave>` | `env_offline`, `unknown_account`, `no_policy`, `budget:<motivos>` (ex.: `budget:after_cutoff+band_closed`), `conflict`, `autonomy_error`, `wip_limit`, `no_eligible` |
| `parked` / `resumed` / `resume_failed` / `unparked` | estacionamento pelo limite real | `item:<owner/repo#n>` | a janela (`five_hour`, `seven_day`) |
| `ended` / `end_failed` | sessão autônoma ociosa encerrada (ou o `session.kill` recusado) | `item:<owner/repo#n>` | `pr_aberto` (a issue tem PR mesclado ou está em revisão, ou PR contra outra base) ou `sessao_ociosa` (ociosa sem PR por `idle_timeout_min`) |
| `feedback_sent` | pedido de correção enviado ao agente (#184), com o head | `item:<owner/repo#n>` | `ci_falhou` ou `review` |
| `merge_requested` | pedido de merge enviado ao agente (#184), com o head | `item:<owner/repo#n>` | `ci_verde` |
| `blocked` | sessão encerrada e issue em `bloqueado` (#184) | `item:<owner/repo#n>` | `ci_tentativas_esgotadas`, `aguardando_voce` ou `sem_progresso` |
| `continue_failed` | o ambiente recusou o `session.continue` com texto (#184) | `item:<owner/repo#n>` | `ci_falhou`, `review` ou `ci_verde` |
| `refused` | ambiente autônomo sem o texto no `session.continue` (#184) | `env:<env_id>` | `env_outdated` |
| `paused` / `unpaused` | pausa e retomada | `hub` | — |
| `analysis_started` | sessão de análise iniciada ou acordada (#215) | `project:<owner/repo>` | `planejamento` ou `reanalise` |
| `analysis_done` | a sessão de análise gravou as dependências (#215) | `project:<owner/repo>` | `planejamento` ou `reanalise` |
| `analysis_failed` | a sessão de análise não iniciou, sumiu ou parou (#215) | `project:<owner/repo>` | o código do início recusado, `sessao_encerrada`, `parada` ou `continue_failed` |
| `analysis_ended` | fim da janela, modo desligado ou ambiente sem a análise (#215) | `project:<owner/repo>` | `fim_da_janela` |
| `dependency_cycle` / `dependency_unknown` | ciclo de dependências / bloqueante fora do espelho (#215) | `cycle:<owner/repo>` / `deps:<owner/repo>` | o próprio `kind` |
| `analysis_unsupported` | ambiente do modo anterior à 2.24 (#215) | `analysis:<env_id>` | `analysis_unsupported` |
| `dependency_edited` | aresta corrigida à mão (#215) | `item:<owner/repo#n>` | `add`, `remove` ou `reset` |

`refused`, `start_failed`, `end_failed`, `continue_failed`, `dependency_cycle`, `dependency_unknown` e `analysis_unsupported` só são gravados de novo quando a causa muda no mesmo escopo (o laço roda a cada minuto): o `reason` ou o texto (`message`) sem os números. Assim o limite de trabalho em andamento que passa de "2 de 2 sessões" a "3 de 3 PRs abertos" vira evento novo, mas o uso do plano que sobe de 41% para 42% não. Situações normais (ambiente ocupado, pausado, vez de outra conta) não viram evento; aparecem no status. Cada evento novo manda o push `hub.autopilot.changed` (sem dados) às UIs, também à web.

**Métodos:**

- `hub.autopilot.status` → `AutopilotStatus`: `settings`, `last_tick_at`, `now`, `accounts` (as contas com política: `decision` e a janela esgotada, se houver), `projects` (cada projeto autônomo na ordem do agendador: ambiente e se está online, conta, `blocked`/`blocked_message` — `paused`, `env_offline`, `unknown_account`, `no_policy`, `parked`, `budget:…`, `conflict`, `autonomy_error`, `analysis`, `env_busy`, `wip_limit`, `account_turn` ou `no_eligible` —, `next`, `probe` (o início é a sonda sem leitura), `analysis` (a rodada de análise: `planning`, `ready`, `reanalysing` ou `failed`), `analysis_unsupported` e a fila com o `skip` de cada item: `epic`, `epic_run` (sub-issue de um épico com execução ativa, que o motor do épico dirige), `status`, `not_in_mirror`, `not_approved`, `no_priority`, `no_model`, `live_session`, `dependency_cycle`, `blocked_by` ou `analysis_pending`, mais `blocked_by`, `dependencies` e `order`, #215), `sessions` (as vivas nos ambientes autônomos), `parked` e os 50 eventos mais recentes. Não tem efeito: é a decisão do ciclo calculada agora.
- `hub.autopilot.events { limit?, before? }` → eventos do mais novo ao mais velho (`limit` até 500; `before` = id, para paginar).
- `hub.autopilot.pause` / `hub.autopilot.resume` → `AutopilotSettings`.
- `hub.autopilot.set { max_sessions_per_env?, idle_timeout_min?, max_ci_attempts?, waiting_timeout_min? }` (ao menos um; todos são conferidos antes de gravar; sessões por ambiente de 1 a 8, minutos de sessão autônoma ociosa sem PR de 0 a 1440, 0 = nunca; tentativas de correção do CI de 0 a 10, 0 = bloqueia na primeira falha; minutos em "Aguardando você" de 0 a 1440, 0 = nunca) → `AutopilotSettings`; só no desktop. No painel do piloto, em **Ajustes do agendador** (desktop).

- `hub.autopilot.deps.set { owner, repo, number, blocker, action, reason? }` → `{ dependencies }` (#215, veja "Análise de dependências" acima).

Na web (`/web/ws`) entram `status`, `events`, `pause`, `resume`, `digest`, `wip` e `deps.set`; as chaves de conta viram `conta-N` (como em `hub.plan.accounts`). A política (`hub.autopilot.policy.*`) e o `set` continuam só no desktop.

### Painel do piloto e resumo da manhã (`hub.autopilot.digest|wip`)

Hub 1.20 (#185, épico #178).

**Painel:** **Hub › Piloto automático › Painel do piloto**, no desktop e na PWA (ao lado do Orçamento do plano, que fica só no desktop). Lê `hub.autopilot.status` e relê a cada push `hub.autopilot.changed`. Mostra:

- o estado: **Pausado**; **Desligado** (nenhuma conta com política); **Ligado** (alguma conta pode iniciar agora, ou um projeto inicia a sonda sem leitura); **Aguardando faixa** (o horário não permite: faixa fechada, fora das faixas ou depois do corte); ou **Aguardando orçamento** (o uso está no limite);
- por conta, "agora pode usar até X% da semanal", os motivos de não iniciar, a próxima faixa elegível (no fuso do aparelho) e o limite real atingido;
- a fila de cada projeto autônomo, com o motivo de cada item que ficou de fora (sem modelo, sem rótulo de aprovação, sem prioridade, fora do backlog, épico, fora do espelho, sessão em andamento), o motivo do projeto (ex.: limite de trabalho em andamento), a sonda sem leitura, e a branch de integração com as issues à frente da base, o link do PR, o conflito e o erro, se houver;
- as sessões autônomas vivas e as estacionadas (com quando retomam) e os eventos recentes;
- o botão **Pausar tudo** (e **Retomar**), também na PWA.

Na web, as contas chegam como `conta-N`.

**Resumo da manhã:** gerado pelo **hub**, no mesmo laço do agendador (`cthubd::autopilot::digest::run`, a cada minuto), sem depender da UI aberta.

- **Quando:** em todo dia útil, no horário da política (`digest_at_min`, padrão 09:00, no fuso dela). Dia útil é o dia com uma faixa marcada como dia útil **e** de segunda a sexta: nunca sai em fim de semana. Sai uma vez por dia: o resumo fica na tabela `autopilot_digest` (migração 37) com o dia local único. Com o hub fora do ar no horário, sai quando ele voltar, no mesmo dia.
- **Qual política:** o resumo é um só para o hub. Vale a política da primeira conta com política (pela chave da conta). Sem política nenhuma (piloto desligado), sem horário (`digest_at_min: null`) ou sem projeto no modo autônomo, não há resumo.
- **Conteúdo**, desde o resumo anterior (o primeiro cobre as últimas 24 h), por projeto autônomo:
  - as issues com PR mesclado na branch de integração no período (pelo espelho `pr_cache`: `base` = a branch, `state = merged`, `updated_at` no período, a mesma hora de merge que a conclusão das issues usa);
  - as issues em `bloqueado` agora, com o motivo da última mudança de status feita pelo hub (`DigestIssue.reason`, hub 1.23: a pessoa na UI do hub ou o piloto automático; o motivo de um evento do ambiente não entra, porque pode vir do agente). A Visão geral mostra "Bloqueadas: #N (motivo)";
  - as decisões autônomas sem revisão (todas, e quantas são do período);
  - as issues à frente da base;
  - as issues da fila esperando um bloqueante ainda não pronto (`waiting_blocker`, #215);
  - o link do PR `branch → base`, do relato do ambiente do modo (`autonomy_report.pr_url`, porque esse PR não é de work item e não entra no `pr_cache`), com o resumo dos checks do head desse PR no espelho do hub (`ci`, ex.: "3 checks, 1 falhou", #129, hub 1.21; o sync do hub lê esse PR e os checks dele, veja "Sincronização com o GitHub" em docs/ambiente.md). Sem PR aberto ou com os checks ainda não lidos, o CI aparece como "sem dados no espelho" (`ci: null`).

  E, por conta com política, o uso da semanal: o atual, o do resumo anterior e quanto subiu no período (com a semanal renovada no meio, o uso desde o reset). No primeiro resumo não há resumo anterior para a diferença: "quanto subiu" é o uso atual da semanal, desde o reset dela, e não o das últimas 24 h.
- **Sem texto do agente:** o resumo leva números, títulos das issues (do GitHub), contagens, uso e links; nunca a mensagem de uma decisão, evento ou sessão. A notificação da Web Push (`morning_digest`) leva só o nome do projeto, as contagens e o link para a Visão geral.
- **Avisos:** o resumo novo manda o push `hub.autopilot.changed` às UIs e a Web Push `morning_digest`. Na **Visão geral** do Hub, o card "Resumo da manhã" mostra o último resumo (o card não aparece antes do primeiro).

**Issues à frente da base:** as issues do projeto em `em_revisao` com um PR mesclado na branch de integração. Quando o PR da branch para a base é mesclado, elas vão a `concluido` e saem da conta. A **Visão geral do projeto** autônomo mostra o card "Modo autônomo" com a branch, o número de issues à frente da base, os números delas, o link do PR e o aviso de conflito ou de erro na branch, se houver.

**Métodos:**

- `hub.autopilot.digest { limit? }` → `MorningDigest[]`, do mais novo ao mais velho (padrão 1; o hub guarda os 60 últimos). Cada um traz `local_day`, `at`, `since`, `projects` (`DigestProject`: `branch`, `base`, `merged`, `blocked`, `decisions_pending`, `decisions_new`, `ahead`, `pr_url`, `ci`, `conflict`, `error`) e `usage` (`DigestUsage`: `account`, `weekly_used`, `resets_at`, `weekly_before`, `delta`). Na web, `account` vira `conta-N`.
- `hub.autopilot.wip { owner?, repo? }` → `AutonomyWip[]`: a branch de integração de cada projeto autônomo (ou só do projeto pedido), com `ahead` (número e título das issues à frente da base), `pr_url`, `ci`, `conflict` e `error` (a mensagem do relato `error` da branch, ou `null`; campo opcional, ausente num hub anterior). O `hub.autopilot.status` traz o mesmo em `wip`.

### Execução de épico (épico #295)

A execução de épico roda as sub-issues de um épico com um **plano por agente** e um **motor determinístico** no hub, disparada à mão pelo desenvolvedor num ambiente. O estado fica no `hub.db` (migração 46): a execução (`epic_run`, uma ativa por épico e várias por ambiente), as versões do plano, o estado de cada sub-issue (nó), a fila de pedidos de decisão e os eventos do motor.

- **Estados da execução:** `planejando`, `aguardando_aprovacao`, `executando`, `pausado`, `estacionado`, `replanejando`, `integrando`, `aguardando_merge`, `concluido` e `cancelado`. Transição fora da tabela é recusada.
- **Estados do nó:** `pendente`, `pronta`, `em_execucao`, `em_pr`, `mesclada`, `assumida`, `estacionada` e `bloqueada`. `assumida` e `estacionada` guardam o estado anterior, para onde o nó volta. `mesclada` é final e vale de qualquer outro estado: o PR mesclado na `wip` é fato, mesmo de uma sub-issue que o motor nunca iniciou (#395).
- **Plano versionado:** a sessão de plano grava um rascunho, que lê as arestas vivas do projeto (as da análise e as corrigidas à mão). Gravar de novo antes da aprovação (um ajuste pedido na sessão, ou outro plano) cria a versão seguinte, e o rascunho anterior fica `substituido`: a aprovação de uma versão que mudou é recusada (#442). A aprovação congela a versão (nós, arestas e a impressão digital de cada sub-issue) e exige modelo em todo nó. A sub-issue que já tem PR mesclado na `wip` (resolvida numa sessão manual, por exemplo) nasce `mesclada`, com o PR (#395). Replanejar cria a versão seguinte, e os nós já mesclados continuam mesclados.
- **Sessão de plano (#299):** uma sessão do projeto iniciada pelo hub com `session.start_project { …, epic_plan: <épico> }` (ambiente 2.25), com o modelo forte padrão (`opus`, esforço `high`). Ela grava pela ferramenta MCP `epic_set_plan { nodes: [{ number, model, effort?, areas, reason?, blocked_by: [{ number, reason }] }], summary?, proposals? }`, que o ambiente repassa ao hub (`POST /agent/v1/epic/plan`, token de agente). Só a sessão de plano da execução ativa, no ambiente da execução, grava. O hub recusa sub-issue fora do épico e ciclo no grafo (as arestas informadas, menos as removidas à mão, mais as manuais), com a causa no erro. A gravação substitui as arestas de análise de todas as sub-issues do épico (as manuais ficam), grava o rascunho e leva a execução a `aguardando_aprovacao` (evento `plan_saved`). Propostas de sub-issue nova ou dividida ficam no plano: a sessão não cria issues.

- **Motor (#297, #298):** um laço no processo do hub (a cada minuto e a cada mudança pela UI) monta a fotografia de cada execução ativa e aplica a decisão pura (`cthubd::epic_run::plan`) pelo canal reverso. Não depende do modo autônomo do projeto nem da política de orçamento; da conta do ambiente usa só a leitura do plano.
  - **Branch de integração (#341):** sem a `wip` do épico no hub, antes da sessão de plano o motor pede ao ambiente da execução `epic_run.prepare { owner, repo, epic, title }` (ambiente 2.29). O ambiente usa a branch registrada no work item do épico ou calcula o nome pelo padrão do projeto (`wip/<n>-<slug>`). Se ela já está no `origin`, nada muda; se existe só no clone (uma sessão antiga do épico a criou sem push), sobe a local; senão, nasce de `origin/<base>`. A branch fica registrada no work item do épico, sem worktree, e o hub a grava no espelho no mesmo ciclo (evento `wip_ready`). Não é preciso abrir uma sessão do épico antes. A falha (base inexistente, push recusado) e o ambiente anterior ao 2.29 viram `refused` com `sem_wip`, e o motor tenta de novo no ciclo seguinte.
  - **Saúde da `wip` na execução nova (#396):** a execução nova de um épico já integrado (a anterior mesclou o PR `wip → base`, e a branch foi apagada) não roda mais sobre a `wip` que sobrou no work item. Com o ambiente 2.33, toda execução em `planejando` passa pelo `epic_run.prepare` antes da sessão de plano, mesmo com a `wip` registrada, uma vez por execução (até o `wip_ready`). O hub manda `integrated: true` quando o espelho tem o PR `wip → base` do épico mesclado. O ambiente confere a branch no `origin`:
    - **ausente:** nasce de novo de `origin/<base>`, com o mesmo nome (`published: recreated` quando estava registrada). A cópia do clone só sobe se tiver trabalho fora da base e o épico não tiver sido integrado; a cópia velha fora de uso passa a apontar para a nova;
    - **presente e atrás da base:** a base entra nela antes do plano, por fast-forward quando a `wip` está toda na base, senão por merge, nunca com force (`aligned: updated`);
    - **conflito com a base:** nada é enviado (`aligned: conflict`, com `conflict_files`), e entra o pedido `wip_conflito`, que segura o plano. `conferir_de_novo` prepara outra vez (traga a base para a `wip` antes); `seguir` libera a `wip` como está, e a sessão de integração resolve o conflito no fim.

    O `wip_ready` diz qual foi o caso. A execução que já passou de `planejando` não é conferida de novo. O ambiente anterior ao 2.33 segue com a `wip` registrada, como antes.
  - **Sessão de plano:** em `planejando` ou `replanejando`, o motor inicia a sessão de plano (modelo e esforço escolhidos no disparo; padrão `opus`, `high`). Se ela terminar sem gravar, o motor abre outra, até 2 seguidas (`PLAN_MAX_ATTEMPTS`, contadas desde o disparo, a última decisão respondida, o plano gravado, a aprovação ou o pedido de replanejamento). Na seguinte, abre o pedido `plano_falhou` e não abre sessão nova até a resposta. O ambiente sem token de agente, que não o recebe do hub, recusa a sessão com `AGENT_TOKEN_MISSING` (-32054), e o pedido entra na hora. A sessão de plano interrompida (ambiente reiniciado) é retomada com `session.resume` na mesma conversa, sem contar tentativa, até 3 vezes por hora (evento `plan_revived`); a retomada recusada conta como sessão encerrada.
  - **Sessão de plano até a aprovação (#442):** depois de gravar o plano, a sessão continua aberta em `aguardando_aprovacao`, à disposição do desenvolvedor ("Abrir a sessão de plano" na tela de aprovação): ele pergunta sobre o plano ou pede um ajuste, e a sessão grava a versão seguinte. Nesse estado não há aviso de sessão parada (ociosa, esperando você ou além do teto) nem estacionamento: ela só espera. O motor a encerra na aprovação (evento `plan_session_ended`), o cancelamento a encerra na hora (o mesmo evento), e "Pedir outro plano" manda o pedido, com o motivo, à sessão viva pelo `session.continue` (ambiente 2.36, evento `plan_replan_sent`, uma vez por pedido); os prazos de sessão parada contam desse envio, e o envio conta como tentativa em `PLAN_MAX_ATTEMPTS`. Com o ambiente anterior ao 2.36, o envio recusado ou a sessão já encerrada, o motor troca a sessão por uma nova (`plan_session_ended`, depois `plan_started`), sem contar tentativa falha.
  - **Início:** a sub-issue pronta (todos os bloqueantes mesclados na `wip`; o bloqueante de fora do épico, mesclado na base ou concluído) inicia com `session.start { …, epic_run: { base: <wip> } }` (ambiente 2.26), com o modelo e o esforço do nó. Respeita o paralelismo e não roda junto sub-issues com áreas sobrepostas; sub-issue sem áreas não conflita. Entre as prontas, a ordem de início (#398) é a **onda** (a profundidade no grafo de bloqueio do plano, a mesma da tela de aprovação), depois **quantas sub-issues ela destrava** (descendentes no grafo, mais primeiro), depois a posição no plano. A sub-issue `bloqueada` que ainda tem sessão ou PR continua ocupando a vaga e as áreas (#341). O sync com o GitHub acorda o motor quando aplica PRs, sem esperar o ciclo de 1 minuto. **Consulta dirigida (#403):** enquanto há execução ativa com PR aberto na `wip` (no espelho), o hub relê esses PRs pelo número a cada 20 s (`GET /repos/{o}/{r}/pulls/{n}` com `If-None-Match`; o `304` não gasta a cota), com os ETags em memória, separados dos do sync. O PR que deixou de estar aberto (mesclado, fechado ou sumido) dispara o sync completo daquele projeto, que continua sendo a fonte da verdade, e o motor acorda em seguida: o merge chega ao motor em segundos, não no próximo sync periódico (`gh_sync_interval_secs`). Sem execução ativa, nenhuma consulta extra. **Aviso da sessão (#399, ambiente 2.34):** o hook `PostToolUse` do ambiente vê o `gh pr merge` bem-sucedido e grava o evento `pr_merge_seen`, que o ambiente envia na hora; ao ingerir o evento (`IngestResult.pr_merges_seen`), o hub roda o sync completo daquele projeto (projeto GitHub) e acorda o motor, sem esperar a consulta dirigida. O evento do nó `mesclada` diz quanto o motor levou para perceber o merge ("percebido 12 s depois do merge"; a hora do merge é o `updated_at` do PR no espelho).
  - **Fechamento:** o mesmo do piloto (#184), com a base `wip/<épico>`: correção do CI (conta tentativa), review de colaborador e o pedido de merge com rebase. Tentativas esgotadas, PR parado, sessão sumida e rebase sem resposta viram pedidos de decisão; o nó fica `bloqueada` e a sessão continua viva.
  - **Merge na `wip`:** o nó fica `mesclada`, de qualquer estado (também `pendente` ou `pronta`, quando o PR foi mesclado fora do motor, #395), a sessão é encerrada, e os demais nós com PR recebem o pedido de rebase. Depois, o motor pede ao ambiente `worktree.remove { owner, repo, gh_number }`: a etapa "worktree" da limpeza, sem esperar `min_idle_hours` e com as mesmas proteções (sem `--force`; recusa com sessão viva, mudança não commitada ou commit não enviado). Removido, aparece nos eventos (`worktree_removed`); recusado, o motivo fica no nó (`worktree_kept`) e a execução segue. A branch local e a remota continuam com a limpeza normal.
  - **Sessão esperando você (#341):** o agente que pede permissão ou faz uma pergunta no terminal fica parado, e a sessão segue `running`. O motor vê o pedido pelo evento `needs_human` (hook `Notification` do Claude Code): com a sessão rodando, sem nenhum evento depois do pedido e sem entrada pelo teclado, depois de 5 minutos entra o pedido `sem_progresso`, com a mensagem do agente. Assuma para responder no terminal e devolva ao motor depois. Do mesmo jeito, o texto do motor (correção, merge, rebase) que não chega ao agente, porque algo na tela o segura (um diálogo do próprio Claude Code, por exemplo), deixa a sessão ociosa sem trabalhar desde o envio: depois de 5 minutos entra o pedido `sem_progresso`. "Devolver ao motor" esquece o pedido de merge já enviado, e o motor o manda de novo; o pedido de correção não é reenviado (contaria tentativa).
  - **Sessão de plano ou de integração parada (#400):** as duas entram na mesma regra das sub-issues, e o pedido `sem_progresso` sai da execução (sem sub-issue), com a mensagem do agente: a sessão esperando você (`needs_human` sem evento nem entrada pelo teclado depois) por 5 minutos; a sessão ociosa por 15 minutos sem gravar o plano (a de integração, sem PR aberto; com o PR aberto a ociosidade é a espera do CI e do merge); e, só na sessão de plano, um teto de 60 minutos de duração. As respostas são assumir (a sessão fica, e os prazos recomeçam da resposta) e reiniciar a sessão (o motor encerra a atual e inicia outra); para desistir, cancele a execução.
  - **Ambiente fora do ar ou reiniciado (#341):** sem o canal do ambiente, o motor não inicia, não envia e não pede decisão: espera. A sessão de sub-issue que volta `interrupted` (ambiente reiniciado, processo derrubado) é retomada com `session.resume` na mesma conversa, e o nó passa à sessão nova (evento `revived`), até 3 vezes por hora por nó; depois disso, ou com a retomada recusada (transcript perdido, worktree sumido), entra o pedido `sem_progresso`. A retomada leva as marcas da sessão (sessão de plano e de análise do piloto), e o nó estacionado retomado também segue na sessão nova. A tela da execução mostra o estado do ambiente e avisa quando ele está fora do ar.
  - **Orçamento:** com a janela de 5h ou a semanal da conta em 100% antes do reset, a execução estaciona e retoma sozinha em `resets_at` + 5 min. As sessões ociosas estacionam, e nada inicia até lá. A pausa manual tem precedência e não é retomada pelo reset.
  - **Propostas no plano (#444):** a sessão de plano propõe, em `proposals`, uma sub-issue nova (`nova`) ou as partes de uma grande demais (`dividir`, com `from`), com os campos de um nó: modelo e esforço, áreas, `blocked_by` (uma issue que já existe, `number`, ou outra proposta, `proposal`, o índice em `proposals`), `blocks` (as sub-issues do plano que esperam por ela), a posição na ordem e a justificativa. O hub recusa a proposta incompleta e o ciclo que passa por ela. Na tela de aprovação, cada proposta já aparece nas ondas como um nó provisório ("nova" ou "divide #N"), com o modelo editável; o plano em vigor guarda o nó com um número negativo (`-1` para a primeira proposta) até a issue existir. Na divisão, a original sai do plano e quem dependia dela passa a depender de todas as partes; com `keep_original`, ela fica, bloqueada pelas partes, para o que sobrar rodar depois. A original que saiu fecha com o épico (um `Closes` no PR de integração) quando todas as partes viraram issue; com alguma parte ignorada, ela fica aberta.
  - **Criação das propostas (#444):** na aprovação, o hub cria as issues no GitHub, com o token do projeto, e as liga ao épico como sub-issues; cada criada troca o número provisório pelo dela no plano em vigor (nós e arestas) e ganha o nó da execução, que inicia quando os bloqueantes ficam mesclados (evento `proposal_created`, com o número). A ligação ao épico que falha não desfaz a issue: ela entra no plano, e o evento pede a ligação à mão. A proposta sem issue nunca fica mesclada: segura quem depende dela e a integração. Antes de criar de novo, o hub procura no espelho a sub-issue aberta do épico com o título da proposta, atualizada depois da aprovação e fora do plano: a criação interrompida (o hub caiu entre criar e gravar) é adotada, sem duplicar a issue. No plano aprovado antes do #444, as propostas não esperam issue: a aprovação antiga já as tratou, e as criadas aparecem como sub-issues fora do plano. A criação que falha (evento `proposal_failed`, com a causa), ou que não termina em 10 minutos (`PROPOSAL_GRACE_MS`), vira um pedido `proposta_falhou` só, com todas as que faltam; o pedido fecha sozinho quando nenhuma falta mais. No Jira, o hub não cria a issue: o pedido diz para criá-la no rastreador e ligá-la ao épico.
  - **Sub-issue fora do plano (#444):** com a execução em `executando`, cada sub-issue aberta do épico no espelho que não está no plano em vigor (nem é a original dividida, nem uma proposta) gera o pedido `issue_fora_do_plano`, e a integração não começa enquanto ela estiver aberta e sem resposta. O pedido fecha sozinho quando a sub-issue fecha ou entra no plano.
  - **Integração (#302):** com todas as sub-issues do plano em vigor mescladas e nenhuma sub-issue aberta fora do plano sem resposta (#444), a execução vai a `integrando`. O motor inicia a sessão de integração, uma sessão do épico na `wip`, com o modelo da sessão de plano, e a reinicia se ela terminar sem abrir o PR. A sessão:
    - valida a `wip` (build, testes, revisão do conjunto);
    - roda o `/code-review` só se o plano aprovado o pediu;
    - abre o PR `wip → base` com o corpo que o hub monta: o resumo e uma linha `Closes #n` por sub-issue mesclada, pela original dividida que saiu do plano (#444), mais a do épico (no Jira, as chaves). O GitHub só fecha com Closes, Fixes ou Resolves.

    Com o PR aberto, a execução fica em `aguardando_merge`. Falha de CI e review de colaborador voltam à sessão, mas o merge nunca é pedido: o PR verde esperando o desenvolvedor não conta como parado. Com o PR mesclado, o motor encerra a sessão de integração (`integration_ended`, também com a sessão já parada) e, no ciclo seguinte, conclui a execução (`concluido`); fechado sem merge, a integração recomeça.

    Só o PR desta execução conclui (#396). Ao nascer, a execução grava o piso do PR de integração (`integration_pr_floor`, migração 53): o maior número de PR do épico já fechado ou mesclado no espelho. O PR `wip → base` mesclado com número até o piso é de uma execução anterior e é ignorado. A execução criada antes da migração fica sem piso e segue como antes.
  - **Erro no ciclo (#395):** o erro de uma execução não para as outras: o motor registra e segue para a próxima. O erro fica no log do motor da execução (tabela `epic_run_log`, migração 52), uma linha por mensagem seguida, com a primeira e a última ocorrência e quantas vezes repetiu. O evento `cycle_failed` sai quando a mensagem muda, sem repetir a cada minuto, e `cycle_recovered` quando o ciclo volta a passar; aí o erro é marcado como resolvido. Pausar, retomar ou disparar de novo não resolve: é preciso corrigir a causa.
  - **Sub-issue assumida (#301):** quando o desenvolvedor digita na sessão de uma sub-issue (o teclado da UI; o ambiente grava `human_input`, no máximo um por minuto, ambiente 2.27), o nó fica `assumida`, com `assumed_since` e o evento `assumed`. O motor não manda nada à sessão, não a encerra e não conta falta de progresso até "devolver ao motor" (`hub.epic_run.handback`). Aí o nó volta ao estado anterior, e o motor reavalia o PR e o CI. O texto que o próprio motor manda (`session.continue`) não assume. Abrir o terminal para acompanhar também não assume (#341): o que o xterm responde sozinho às consultas do agente (atributos, posição do cursor, cores, modo do teclado, foco) e o mouse sem botão (passar o cursor sobre o terminal e a roda, com o rastreamento de movimento que o Claude Code liga) não contam como entrada humana; ao reproduzir a tela da sessão, a UI nem repassa essas respostas. Várias entradas no mesmo instante gravam um evento só. Quando uma entrada que começa com uma sequência de controle assume a sessão, o log do ambiente registra o formato dela (`ESC[…`), nunca o texto. Entrada pelo Remote Control do claude.ai não passa pelo ambiente e não é detectada.
- **RPC (hub 1.26, também na web):**
  - `hub.epic_run.start { owner, repo, epic, env_id, max_parallel?, plan_model?, plan_effort? }`: o ambiente precisa ter o projeto atribuído, o canal aberto e o protocolo da sessão de plano (senão a RPC recusa com a mensagem, sem criar a execução; o diálogo "Executar épico" lista só esses ambientes), e o épico precisa de sub-issues no espelho; a branch de integração, se faltar, o motor cria antes do plano;
  - `hub.epic_run.approve { run_id, version, max_parallel?, code_review? }`: congela a versão e as impressões digitais;
  - `hub.epic_run.replan { run_id, reason? }`, `pause { run_id, reason? }`, `interrupt { run_id }` (pausa e encerra já as sessões, que estacionam e voltam com `session.resume`), `resume`, `cancel`, `set_parallel { run_id, max_parallel }`, `set_code_review { run_id, code_review }` (liga ou desliga o `/code-review` da integração depois da aprovação, até a sessão de integração começar; botão em Vagas, #341);
  - `hub.epic_run.decide { decision_id, answer, blocker? }`: `assumir`, `mais_tentativas` (zera as tentativas), `reiniciar` (encerra a sessão e a sub-issue volta a pronta), `manter` (aceita a sub-issue alterada), `tentar_de_novo` (outra sessão de plano; no pedido `proposta_falhou`, cria de novo as issues que faltam), `ignorar` (no `proposta_falhou`, as propostas sem issue saem do plano, evento `proposal_ignored`; a original dividida que fica sem nenhuma parte volta como sub-issue fora do plano, e quem esperava pelas partes passa a esperar por ela; no `issue_fora_do_plano`, a sub-issue fica de fora nesta execução), `incluir` (a sub-issue fora do plano: replanejar), `fechar` (o hub fecha a sub-issue fora do plano no GitHub como não planejada; falhou, ou no Jira, a RPC recusa com a causa e o pedido segue), `conferir_de_novo` (a `wip` passa de novo pelo `epic_run.prepare`), `seguir` (a `wip` em conflito com a base segue como está), `replanejar` e `aguardar` (com `blocker`, a sub-issue espera essa issue: a aresta manual entra na versão em vigor e no projeto, a sessão sai, e a sub-issue volta a `pendente`; sem `blocker`, fica bloqueada);
  - `hub.epic_run.handback { run_id, number }`: devolver ao motor;
  - leitura: `hub.epic_run.list`, `status { run_id }` (`EpicRunView`: execução, plano, nós, pedidos, eventos e títulos; desde o hub 1.33, `log`, as 50 linhas mais recentes do log do motor, e `cycle_error`, o erro ativo do ciclo, #395; `preview`, o rascunho com as propostas aplicadas, como a aprovação o congela, #444) e `events { run_id, after?, limit? }`.
  - A UI recebe `hub.epic_run.changed` a cada mudança.
- **Eventos:** `created`, `wip_ready`, `plan_started`, `plan_revived`, `revived`, `plan_failed`, `plan_saved`, `plan_session_ended`, `plan_replan_sent`, `plan_approved`, `replan_requested`, `status`, `node`, `started`, `start_failed`, `resumed`, `feedback_sent`, `merge_requested`, `rebase_requested`, `ended`, `worktree_removed`, `worktree_kept`, `decision_requested`, `decided`, `handback`, `paused`, `unpaused`, `interrupted`, `parallel_set`, `cancelled`, `rescheduled`, `refused` (`env_outdated`, `sem_wip`), `continue_failed`, `proposal_created`, `proposal_failed`, `proposal_ignored`, `external_wait`, `external_ready`, `cycle_failed` e `cycle_recovered`. As recusas não se repetem enquanto a causa é a mesma.
- **Pedidos de decisão e replanejamento (#300):**
  - A sessão de uma sub-issue avisa que o plano está errado com a ferramenta MCP `epic_report_blocker { reason, suggestion? }` (ambiente 2.28), que vai a `POST /agent/v1/epic/blocker`. Só a sessão do nó grava: a sub-issue fica `bloqueada` e entra o pedido `plano_errado`.
  - As opções por origem são:
    - `plano_errado`: aguardar ou replanejar;
    - `ci_esgotado`: assumir, mais tentativas ou replanejar;
    - `sem_progresso`: assumir, reiniciar ou replanejar (da sessão de plano ou de integração, sem sub-issue: só assumir ou reiniciar);
    - `conflito_rebase`: assumir ou replanejar;
    - `issue_alterada`: manter ou replanejar;
    - `plano_falhou` (da execução, sem sub-issue): tentar de novo. Para desistir, cancele a execução;
    - `wip_conflito` (da execução, sem sub-issue, #396): conferir de novo ou seguir;
    - `proposta_falhou` (da execução, sem sub-issue, #444): tentar de novo, ignorar ou replanejar;
    - `issue_fora_do_plano` (#444): incluir (replanejar), ignorar nesta execução ou fechar.
  - Quando a sub-issue é mesclada na `wip`, os pedidos pendentes dela são encerrados pelo motor (resposta `resolvido`, por `motor`, com o evento `decided`): o merge resolveu o que eles pediam, e nenhuma opção serve mais (#341). Do mesmo jeito, a execução concluída ou cancelada fecha os pedidos pendentes dela (resposta = o status, por `motor`); a migração 49 do `hub.db` fecha os que ficaram pendentes em execuções encerradas antes disso.
  - **Replanejar** leva a execução a `replanejando`. A nova sessão de plano recebe a versão em vigor, o estado e o modelo de cada sub-issue e o motivo. Nada novo inicia até a aprovação, e as sub-issues vivas continuam. O plano v2 aprovado segue sem reiniciar as mescladas.
  - Ao aprovar, as propostas da sessão de plano viram sub-issues do épico e nós do plano em vigor (veja "Propostas no plano" acima).
- **Painel (#304):** "Executar épico" no detalhe do épico (com o ambiente, o paralelismo e o modelo da sessão de plano) abre **Hub › Execução de épicos**, também na web e no celular. A tela muda com a fase:
  - **aprovação do plano:** as sub-issues em ondas, com o modelo e o esforço editáveis (`hub.epic_run.set_node`, só no rascunho) e as áreas, com as sobreposições em destaque; dentro de cada onda, a ordem prevista de início (1º, 2º…) e quantas sub-issues cada uma destrava; quando todas as sub-issues têm área em comum duas a duas e o paralelismo escolhido é maior que 1, o aviso "as áreas em comum fazem as sub-issues rodarem uma por vez"; a justificativa e as propostas da sessão de plano, já nas ondas como nós provisórios, com o que a divisão faz com a original (#444); o paralelismo e o `/code-review` na integração; e os botões "Pedir outro plano", "Aprovar e executar" e "Cancelar" (#443: cancela a execução sem aprovar nada e encerra a sessão de plano; também em `replanejando`);
  - **execução:** o estado de cada sub-issue (sessão, modelo, PR, tentativas), "Abrir sessão" e "Devolver ao motor"; a proposta ainda sem issue, com "Criando a issue" ou a causa da falha (#444); a fila de decisões com as opções (em "Aguardar", a issue a esperar); os eventos do motor e, abaixo deles, o **Log do motor** (#395: horário, nível e mensagem dos avisos e erros do ciclo, com quantas vezes repetiu e se já foi resolvido); os controles (pausar, interromper agora, retomar, cancelar e o paralelismo) e as faixas de pausado e estacionado, com o horário da retomada;
  - **integração:** o checklist da sessão, o PR do épico com os `Closes` e o estado "Aguardando o seu merge".

  Enquanto o ciclo da execução falha, uma faixa âmbar no topo da execução, em qualquer fase, mostra a mensagem, desde quando e quantas vezes, e a Sala de controle mostra o item "Épico travado" em "Precisa de você", que abre a execução. Os dois somem quando o ciclo volta a passar.

  O âmbar marca só o que pede o desenvolvedor: plano aguardando aprovação, decisões pendentes, o motor travado e o merge do épico.
- **Web Push:** cada pedido de decisão novo gera a notificação `epic_decision`, com o épico, a sub-issue e o motivo, nunca o texto do pedido.

### Sala de controle: PRs, checks e execuções de épico por projeto (#354)

`hub.control_room.projects` (hub 1.29, também na web, sem parâmetros) devolve `ControlRoomProjects { projects, now }`, um item por projeto do hub na ordem dos projetos. Tudo sai do `hub.db`, sem consulta nova ao GitHub ou ao GitLab. Cada `ControlRoomProject` traz `owner`, `repo`, `name`, `tracker`, `forge` (`github` = PRs, `gitlab` = MRs) e:

- **`prs`:** os PRs/MRs abertos do espelho (`pr_cache`), do mais novo ao mais antigo. Cada um tem `number`, `url`, `head`, `base`, a issue ligada (`issue`, `issue_ref`) e `title`, que é o título da issue ligada, porque o espelho não guarda o do PR. O PR do épico (`wip → base`) entra, ligado ao épico. O PR da `wip/autonoma` não entra: ele fica no bloco do piloto (`hub.autopilot.wip`). Os checks (`checks`) vêm do espelho `pr_checks` (#129):
  - `state`: `success`, `pending` (algum em andamento, ou nenhum check ainda), `failure` (algum falhou; vence os em andamento) ou `none` (sem leitura no espelho, como nos MRs do GitLab, cujos checks o hub não lê);
  - `total`, `failed`, `pending` e o texto pronto (`text`, "2 checks, 1 falhou");
  - `failed_names` (os checks que falharam), `head_sha` e `synced_at`.
- **`epic_runs`:** as execuções de épico ativas. Concluídas e canceladas não aparecem. Cada `ControlRoomEpicRun` traz:
  - o épico (`epic`, `epic_ref`, `title`), o `status`, o `env_id` e `env_online`, que diz se o canal do ambiente está aberto;
  - o progresso pelo plano aprovado em vigor: `done` (sub-issues mescladas na `wip`) e `total`, ambos 0 sem plano aprovado;
  - `current`, as sub-issues com sessão ou PR vivos, na ordem do plano, e `next`, a primeira pronta ou, sem nenhuma pronta, a primeira pendente;
  - `pending_decisions`, os pedidos de decisão pendentes.
- **`stop`:** o motivo de a execução estar parada, ou `null` se ela está andando. Vale só um, nesta ordem:
  1. `motor_travado` (hub 1.33, #395), quando o ciclo do motor falha, com a mensagem do erro e `since` (a primeira ocorrência);
  2. `pausado`, com o motivo da pausa;
  3. `estacionado`, com o motivo e `until` (a retomada);
  4. `aguardando_decisao`, com o texto do pedido pendente mais antigo e a sub-issue dele;
  5. `aguardando_aprovacao`, quando o plano espera aprovação;
  6. `falha`, quando o evento mais recente do motor é `start_failed`, `refused`, `continue_failed` ou `plan_failed`, com a mensagem;
  7. `ambiente_fora`, quando o ambiente da execução está sem canal e o motor espera por ele.

Na web, os textos livres de `stop.reason` (motivo da pausa, texto do pedido, mensagem do motor) passam pela mesma máscara de secrets do log do hub. Caminhos de worktree e ids de sessão não saem por este método.

**Push:** `hub.control_room.changed` (`ControlRoomChanged { project_id }`, também na web) avisa que a tela deve reler. Ele sai em quatro casos:

- quando o sync do GitHub do hub muda os PRs abertos ou os checks de um projeto (`project_id` preenchido);
- quando o sync grava uma leitura nova da release ou das entregas de um projeto (`project_id` preenchido; em `304` não sai);
- quando a ingestão de um ambiente aplica MRs do espelho de um projeto Jira;
- junto de todo `hub.epic_run.changed` (`project_id: null`).

**`hub.projects.release` (#355):** sem parâmetros, devolve um `ProjectRelease` por projeto: `owner`/`repo`, a última release (`release`: `tag`, `name`, `published_at`, `url`) e as entregas na base sem release (`unreleased` e `deliveries`, do merge mais recente ao mais antigo). Três flags dizem como ler o resultado: `supported` (só projeto GitHub com GitHub; `false` vira "—" na UI), `synced` (sem leitura, `release` vazio é "ainda não sei", não "sem release") e `truncated` (a leitura parou no limite de páginas, então `unreleased` é um mínimo). `synced_at` é quando a leitura gravada mudou pela última vez. O hub lê com requisições condicionais (ETag) a cada sync do GitHub, e a UI relê o método junto de `hub.control_room.changed`. Vale também na web.

### Hub fora do ar

Nada para: sessões, hooks e decisões gravam localmente e esperam no outbox, e o ambiente usa a última configuração em cache. Envio e pull tentam de novo com backoff até 5 min. `env.info` e a UI mostram as pendências, o `config_rev` local e a idade dele. O MCP `ledger_list_decisions` com escopo `epic`/`project` devolve as decisões locais com `partial: true` se o hub não responder.

### Versão: hub e ambientes precisam ser iguais (#227)

Hub e ambientes precisam ter a **mesma versão**. Cada lado manda a sua versão do contrato (`protocol`) e a do build (`version`, a do release) nos cabeçalhos `X-Ctower-Protocol` e `X-Ctower-Version`, ao abrir o `/sync/channel` e em cada `/sync/push` e `/sync/config`.

- **Igual:** aceito.
- **Diferente, ou ausente** (ambiente anterior ao handshake): recusado com `426 Upgrade Required` e o corpo `{ "error": "version_mismatch", "message", "hub": { protocol, version }, "env": { protocol, version } ou null }`. A mensagem diz as duas versões. O hub grava a versão que o ambiente informou (`env.protocol` e `env.version`, mesmo na recusa) e registra o motivo no log (`ambiente <nome> recusado: …`). Sem canal, sem envio e sem pull, o ambiente segue com o outbox e a configuração em cache, como em "Hub fora do ar".
- **Sala de controle (Hub › Ambientes):** ambiente de versão diferente (ou sem versão informada) aparece como **desatualizado**, com a versão que ele informou. A ação **atualizar** leva à Manutenção › Ambientes da UI que conhece o ambiente. O hub não atualiza ambiente sozinho: `env.update` fica fora do canal reverso.
- **No ambiente:** o motivo aparece em "Envio ao hub" e em "Configuração do hub" da tela do ambiente, como `hub recusou a versão (426): versão diferente: hub <versão> (protocolo <p>) × ambiente <versão> (protocolo <p>); …`.
- **Depois de atualizar:** o ambiente reinicia com a versão nova e o próximo envio, pull ou reconexão do canal passa sem intervenção. Até lá, a recusa só atrasa o envio, com o mesmo backoff de sempre.
- **Na prática:** atualize o hub e os ambientes na mesma janela. Ambiente de outra versão não sincroniza até ficar igual; o que ele produziu fica no outbox.
- **Capacidades:** `env.info` e `hub.info` trazem `capabilities` (hoje `["version-handshake"]`), para gating por recurso.
- **Fora do handshake nesta versão:** `/sync/done` e `/sync/query/decisions` seguem só com a autenticação de sempre.

### Canal reverso (`/sync/channel`)

Com `hub_url` e `hub.token`, o `ctowerd` abre e mantém um WebSocket com o hub em `ws://<hub>/sync/channel` (o `http://` do `hub_url` vira `ws://`; sem TLS, como o resto do sync). O hub nunca abre conexão com o ambiente, então um ambiente atrás de NAT (WSL, Mac mini em outra rede) continua alcançável. O sync por `/sync/push` e `/sync/config` não muda: um ambiente sem o canal (versão antiga) continua sincronizando, só fica `online: false`.

- **Autenticação:** a mesma do `/sync/config`: token de sync e `X-Ctower-Env-Id`. Token de outro ambiente (ou `env_id` diferente do preso ao token) dá `403`; token de agente ou inválido, `401`. Vindo pela Cloudflare (`Cf-Connecting-IP`), `404`, como todo `/sync/*`.
- **Um canal por ambiente:** a conexão nova do mesmo `env_id` substitui a anterior, que fecha (as chamadas em voo nela falham como offline).
- **Chamadas:** o hub manda `{id, method, params}` e o ambiente responde `{id, result}` ou `{id, error}` com o mesmo despacho do `/ws` dele. Prazo de 30 s por chamada no hub (`-32031` "ambiente não respondeu"); ambiente sem canal, `-32030` "ambiente offline". Só passam os métodos da lista do canal, conferida nos dois lados (o ambiente recusa com `-32601` mesmo que o hub peça): `env.info`, `env.resources` (recursos da máquina, #378), `projects.list`, `dashboard.get`, `tree.get`, `review.get`, `events.list` (#422), `review.mark_reviewed`, `recovery.list`, `recovery.archived`, `transcript.tail`, `session.context`, `session.get`, `session.start`, `session.start_project`, `session.start_gestor`, `session.resume`, `session.kill`, `session.archive`, `session.remote_control.enable`, `hub.sync.now`, `hub.config.changed` (aviso de que a configuração mudou, que só antecipa o pull, #165), `tracker.issue_body` (descrição da issue do Jira para o "Ver issue", #434), `tracker.check_log` (fim do log de um job do pipeline do MR do GitLab para o "Ver log", #134) e `tracker.add_issue` (issue do Jira pelo ID, #148). Ficam de fora o terminal (`session.attach|detach|input|resize|peek` e o canal binário), o shell livre (`shell.*`, #428), `session.permission.*`, `env.update|rollback|check_update`, `env.config.*`, `cleanup.*`, `github.*` e `sync.now`.
- **Pushes do ambiente:** só `session_started`, `session_state`, `session_exited`, `session_archived`, `sessions_interrupted`, `needs_human`, `work_item_status`, `projects_changed` e `alert`; `permission_request` (traz o `tool_input`), `update.status`, `cleanup.status` e `shell_exited` não saem do ambiente.
- **Online em tempo real:** `HubEnv.online` em `hub.envs.list` e `hub.dashboard.get` é o canal aberto agora, e o `/ws` e o `/web/ws` do hub recebem `env.online { env_id, online }` quando ele abre ou fecha. O hub manda ping a cada 30 s; sem resposta em 60 s, o ambiente fica offline. O ambiente reconecta com o mesmo backoff do envio (5 s dobrando até 5 min) e, sem nenhum frame do hub em 90 s, fecha e reconecta.
- **`hub.env.call { env, method, params }`** (#343), no `/ws` e no `/web/ws`: chama `method` no ambiente `env` (o `env_id`) pelo canal e devolve o resultado ou o erro dele. `params` é um objeto (ausente = `{}`). Fora da lista do canal, `-32601` "método indisponível pelo hub: …"; ambiente sem canal agora, `-32030` "ambiente offline: <nome> está sem canal com o hub agora (…)"; `env_id` que o hub não conhece, `-32602`. A PWA usa para iniciar sessões (com `remote_control: true`), retomar, encerrar, ligar o Remote Control (`session.remote_control.enable`), marcar decisões como revisadas (`review.mark_reviewed`) e ler `env.info` e `session.get`.
- **`env.push { env_id, event, data }`:** cada push do ambiente da lista acima chega ao `/ws` e ao `/web/ws` assim; a UI relê a visão do hub com ele.
- **`env_stale` da Web Push em tempo real:** ambiente que abriu canal desde que o hub subiu fica "fora do ar" quando o canal fecha há mais de 1 min (uma notificação por queda); os outros seguem pela idade do último sync (`env_stale_minutes`).

### Sincronizar agora: `ctower hub sync`

Puxa a configuração do hub e envia o outbox na hora, sem esperar o ciclo nem o backoff (a UI usa o botão **Sincronizar com o hub**, método `hub.sync.now`; o resultado do pull vem em `config`). Sai com `1` se o hub não confirmou tudo ou se o pull falhou, e mostra o motivo:

- `hub inacessível: ...`: hub fora do ar ou fora da tailnet. Nada se perde.
- `hub recusou o token de sync (401)`: gere outro com `cthubd add-env <nome>` e grave com `ctower hub set-token`.
- `hub recusou o token de sync (403)`: o token está preso ao `env_id` de outro ambiente (confira o `env_id` gravado com o token).
- `ambiente não ligado a um hub`: falta `hub_url` ou o `hub.token`.

## 4. Poda e backup

Depois que o hub confirma o envio, o ambiente apaga os work items inativos mais velhos que `retention_days` (padrão 30; `0` desliga). **O hub passa a ser a única cópia do histórico**, então o backup dele é crítico.

### Poda no ambiente

Um work item é podado quando **tudo** vale:

- **não está ativo:** `concluido` (com `closed_at`) ou o projeto está desatribuído (`unassigned_at`); e nenhuma sessão dele está em `starting`, `running`, `idle` ou `interrupted` (recuperação pendente conta como ativa). `bloqueado`, `pausado`, `backlog` e os demais nunca são podados enquanto o projeto estiver atribuído;
- **confirmado pelo hub:** o `sync_outbox` está vazio, verificado dentro da transação da poda (o outbox só esvazia com o ack), e o backfill do ledger anterior à replicação já foi feito;
- **velho:** `closed_at` (ou `unassigned_at`) e o `last_event_at` da sessão mais recente passaram de `retention_days`, pelo relógio do ambiente;
- **fora da revisão local:** a revisão das decisões só existe no ambiente, então não é podado o work item com decisão `autonoma` ainda não revisada (nem o épico com decisão pendente numa sub-issue), nem a sub-issue cujo épico ainda tem work item não concluído aqui.

Quando roda: logo depois de um envio sem erro que deixou o outbox vazio, ainda dentro do envio em voo (nunca em paralelo a outro). No laço de envio, no máximo uma vez a cada 10 min; em `ctower hub sync` e `hub.sync.now`, sempre.

O que sai, numa transação `IMMEDIATE`: as linhas `event`, `decision`, `pr_cache`, `session` e `work_item` do item, e os ETags dos PRs do projeto (a próxima busca no GitHub vem completa, e um item recriado não perde o PR). As triggers append-only aceitam o `DELETE` só com o id do work item na tabela `pruning`, marcado e removido antes do commit (mesmo padrão da `purging`). Um candidato que não pode sair (ex.: decisão de outro work item apontando a sessão dele) é desfeito sozinho e fica para a próxima poda, com aviso no log. Depois do commit saem `<data>/sessions/<id>` e o backup do transcript em `<data>/transcripts` (só se nenhuma sessão restante usa o mesmo arquivo ou `tool_session_id`). Falha ao apagar um arquivo vai para o log e não desfaz a poda. Worktrees, branches e o transcript original do agente não são tocados.

Projeto desatribuído há mais de `retention_days` e sem work items restantes: saem também a linha do cache (e com ela a faixa "o que restou para limpar à mão" da UI), os eventos do projeto e o espelho do GitHub dele (`issue_cache`, `pr_cache`, `sync_state`, ETags). Se for atribuído de novo, volta pelo pull com um `id` novo.

Se o work item voltar a ter atividade depois da poda (issue reaberta, sessão nova), o ambiente cria uma linha nova pela chave natural (`owner/repo#n`) e o hub funde com o histórico que já tinha. Os eventos do GitHub têm `uid` determinístico (`gh:issue:<owner>/<repo>#<n>:closed`...); a poda guarda em `pruned_uid` o maior sufixo já usado de cada um, e a mesma transição depois da poda sai com o sufixo seguinte (`:2`, `:3`...), para o hub não descartá-la como duplicada.

`env.info.hub_sync.prune` traz `retention_days`, `pruned_work_items` (total já podado neste ambiente, guardado em `ledger_meta`), `last_run_at`, `last_pruned` e `last_error`. O resultado de `hub.sync.now` traz `pruned`.

```toml
# ~/.config/ctower/config.toml
retention_days = 30    # 0 desliga a poda
```

### Backup do hub

- **Snapshots:** `hub-<AAAAMMDD-HHMM>.db` (UTC) em `backup_dir`, com `VACUUM INTO`, mantendo os `backup_keep` mais novos. Ponha `backup_dir` em outro disco ou num disco sincronizado: o `cthubd` avisa no log e na UI quando ele está no mesmo disco do `hub.db`. Os snapshots cifrados de secrets vão, por padrão, para o mesmo `backup_dir` (veja [Snapshots de secrets](#snapshots-de-secrets)).
#### Backup remoto (disco local, Google Drive, Backblaze B2 e S3)

A seção **Backup do hub** da tela **Hub** configura o destino, a agenda (`backup_interval_hours`), a retenção (`backup_keep`) e as credenciais, e tem **Testar conexão** (grava, relê e apaga um arquivo de prova) e **Fazer backup agora**. A configuração vai para `~/.config/cthub/backup.json` (sem credenciais), vale por cima do `config.toml`, que segue como fallback, e sobrevive a `cthubd update`. Os métodos do `/ws` são `hub.backup.get|set|test|run` e `hub.backup.remote.list`.

| Destino | O que informar |
|---|---|
| Disco local | só a pasta (`backup_dir`), como antes |
| Amazon S3 e compatíveis (MinIO, Wasabi, R2) | bucket, prefixo, região, endpoint (vazio = AWS), access key e secret key |
| Backblaze B2 | bucket, prefixo, endpoint S3 do B2 (`https://s3.<região>.backblazeb2.com`), key id e application key (chave restrita ao bucket) |
| Google Drive | ID de uma pasta dedicada, client ID, client secret e refresh token do OAuth com o escopo `drive.file` |

O Drive usa um refresh token que você gera uma vez (OAuth do tipo "desktop app", escopo `drive.file`, pasta criada para os backups). Service account não é suportado.

- **O que sobe:** depois de cada snapshot local, o `hub-<AAAAMMDD-HHMM>.db` e uma cópia do `secrets.age` (`secrets-<AAAAMMDD-HHMM>.age`, que já é cifrado). Os snapshots de secrets usam, portanto, o mesmo destino remoto; `secrets_snapshot_dir` continua valendo para o disco local.
- **Cifra:** ligada por padrão. O `.db` sobe como `hub-<...>.db.age`, cifrado com `age` para a chave do hub e a de recuperação (a de recuperação abre o backup sem a máquina do hub). Desligar é uma escolha explícita na UI e gera o aviso `backup_remote_unencrypted`, porque o `hub.db` tem o histórico dos projetos em texto claro.
- **Credenciais:** ficam no `secrets.age` como entradas `CTHUB_BACKUP_*` (prefixo reservado, só do hub). Nunca vão para um ambiente pelo sync, não aparecem em `hub.secrets.list`, não podem ser criadas por `hub.secrets.set`, nem entram em `config.toml`, `backup.json`, log ou resposta do `/ws`: depois de salvas a UI só vê "configurado". Credencial em branco no formulário mantém a guardada.
- **Falhas:** o snapshot local sai antes e não depende da rede. Falha no envio é registrada, vira aviso e é repetida só no envio, com espera crescente (5 min, 10, 20... até o intervalo), sem atrasar o próximo snapshot nem o hub.
- **Retenção:** os `backup_keep` objetos mais novos de cada tipo (`hub-*` e `secrets-*`) ficam no destino; os outros são apagados.
- **Avisos de `hub.status`:** `backup_remote_failed` (envio falhando), `backup_remote_credentials` (credencial inválida ou revogada, ex.: token do Drive), `backup_remote_stale` (nenhum envio em 2 × `backup_interval_hours`) e `backup_remote_unencrypted`. O aviso `backup_same_device` some enquanto há envio remoto em dia.

**Restaurar do remoto**, com o serviço parado (a máquina nova precisa do `backup.json` e das credenciais; sem o `secrets.age`, exporte `CTHUB_BACKUP_S3_ACCESS_KEY`/`CTHUB_BACKUP_S3_SECRET_KEY` (ou as do B2 e do Drive) no ambiente):

```sh
cthubd restore --remote                    # lista os snapshots do destino
cthubd restore --remote latest             # baixa, decifra e restaura o mais novo
cthubd restore --remote hub-20261023-1300.db.age --identity recuperacao.key
```

Ele baixa para `~/.local/share/cthub/restore-remote/`, decifra com a chave do hub ou com `--identity` (a chave de recuperação) e segue como `cthubd restore <snapshot>`. A cópia remota do store de secrets (`secrets-*.age`) baixa-se com `cthubd restore --remote` e o nome dela, e abre com `cthubd secrets restore`. A restauração fica só na linha de comando, porque exige o serviço parado.

- **`ctower hub resync`** (no ambiente) põe de novo no outbox tudo o que o ambiente ainda tem, que é **só o que não foi podado** (work items ativos e os recentes), e avisa quantos work items já foram podados ali. Serve para completar um snapshot, não para substituí-lo.

### Backup dos docs

O `docs_dir` é a **única cópia** dos docs (decisão 269) e as exclusões se propagam (262): o backup é a única proteção contra uma exclusão errada. Só o cliente nativo do hub fala com o destino (decisão 261), sem restic, rclone ou outra ferramenta.

- **Pacote:** a cada `docs_backup_interval_hours` (padrão 24; `0` desliga), `docs-<AAAAMMDD-HHMM>.tar.zst` (UTC) com o `docs_dir` **inteiro**, em `backup_dir` (0600). Sem incremental: cada pacote é completo. Links simbólicos entram como links (não são seguidos); o `backup_dir`, se estiver dentro do `docs_dir`, fica de fora. No boot, só gera se o mais novo passou do intervalo.
- **Remoto:** sobe para o mesmo destino do `hub.db`, cifrado com `age` para a chave do hub e a de recuperação, como `docs-<...>.tar.zst.age`. Com a cifra desligada sobe como `.tar.zst`, sob o mesmo aviso `backup_remote_unencrypted`. Falha no envio é repetida só no envio, com a mesma espera crescente do `hub.db`.
- **Retenção:** os `docs_backup_keep` (padrão **7**) pacotes mais novos do prefixo `docs-`, no `backup_dir` e no destino, separados do `backup_keep` do `hub.db`.
- **Limite:** o pacote vai inteiro para a memória no envio; com os docs acima de `docs_backup_max_mb` (padrão 1024, até 4096), o backup **não roda** e avisa.
- **Pasta vazia ou ausente:** não roda e não avisa (sem `docs_dir`, o backup dos docs nem sobe).
- **Avisos de `hub.status`:** `docs_backup_failed` (pacote ou envio falhando), `docs_backup_stale` (nenhum pacote em 2 × `docs_backup_interval_hours`) e `docs_backup_too_large`.
- **Na UI (#444):** Manutenção › Backup e snapshots tem o bloco "Docs dos projetos": pasta, último pacote (data, nome, tamanho), último envio remoto, agenda, retenção e limite (editáveis), os avisos `docs_backup_*` e "Fazer backup agora" (`hub.backup.run { what: "docs" }`; o botão do topo passa a mandar `what: "hub"`). Na PWA, o mesmo estado, só leitura, na Visão geral do Hub.
- **`/ws`:** `hub.backup.get|set|run` trazem o estado em `docs` (separado do `status` do `hub.db`); `hub.backup.set` aceita `docs_interval_hours`, `docs_keep` e `docs_max_mb` (gravados no `backup.json`, por cima do `config.toml`); `hub.backup.run { what }` roda `all` (padrão), `hub` ou `docs`.

**Restaurar** nunca escreve no `docs_dir`: o pacote é extraído numa pasta **nova ou vazia** fora dele, e você copia de lá o que precisar. Não toca no `hub.db`, então roda com o serviço no ar. Entradas com `..` ou caminho absoluto recusam o pacote.

```sh
cthubd restore --remote                                         # lista snapshots e pacotes dos docs do destino
cthubd restore --remote latest --to ~/docs-restaurados           # o pacote dos docs mais novo
cthubd restore --remote docs-20261029-0300.tar.zst.age --to /tmp/docs-0300 --identity recuperacao.key
cthubd restore ~/.local/share/cthub/backups/docs-20261029-0300.tar.zst --to /tmp/docs-0300
```

### Roteiro: recuperar um arquivo dos docs

1. Ache o pacote de antes da exclusão: `ls <backup_dir>/docs-*` ou `cthubd restore --remote` (o carimbo é UTC).
2. Extraia numa pasta à parte: `cthubd restore <backup_dir>/docs-<...>.tar.zst --to /tmp/docs-recuperados` (ou `--remote docs-<...>.tar.zst.age`; numa máquina sem a chave do hub, com `--identity` e a chave de recuperação).
3. Copie de volta só o arquivo: `cp -a /tmp/docs-recuperados/<owner>__<repo>/<caminho> <docs_dir>/<owner>__<repo>/<caminho>`.
4. Apague a pasta temporária (`rm -rf /tmp/docs-recuperados`).

### Roteiro: hub perdido ou trocado

1. Na máquina nova, instale o `cthubd` (seção 1).
2. **Com snapshot:** com o serviço parado, `cthubd restore <snapshot>` (ou `cthubd restore --remote latest`, se o backup estava no Drive, B2 ou S3) e suba o `cthubd`. O comando recusa se houver algo escutando na porta do hub, valida o snapshot numa cópia (o arquivo dele não muda) e guarda o `hub.db` atual como `hub.db.pre-restore-<AAAAMMDD-HHMM>`. Os tokens de sync estão no snapshot; se o endereço mudou, ajuste `hub_url` nos ambientes.
   **Secrets:** siga o [roteiro de perda da máquina do hub](#roteiro-perda-da-máquina-do-hub-secrets).
3. **Sem snapshot:** cadastre de novo os projetos no hub e refaça as atribuições (seção 2). O hub nunca cria projeto a partir do que os ambientes enviam.
4. **Para completar o que veio depois do snapshot (ou sem snapshot):** se for o caso, gere tokens novos (`cthubd add-env`) e grave-os nos ambientes. Em cada ambiente, rode `ctower hub resync` e depois `ctower hub sync`. O que chegar de um projeto ainda não cadastrado fica em **quarentena** no `hub.db`, com aviso no log e na UI do hub, e é reaplicado quando você cadastrar o projeto. Sem snapshot, o histórico já podado nos ambientes se perde.
5. Confira na UI (ou `hub.envs.list`) os ambientes com 0 pendências, as atribuições aplicadas e a quarentena vazia.

### Roteiro: perda da máquina do hub (secrets)

1. Na máquina nova, instale o `cthubd` (seção 1) e restaure o `hub.db` (roteiro acima), com o serviço parado.
2. Pegue o snapshot de secrets mais recente (`secrets-<AAAAMMDDTHHMMSSZ>.age`, o maior carimbo) na pasta sincronizada.
3. Com o serviço parado: `cthubd secrets restore <snapshot>`. Sem a `secrets.key` antiga, o comando pede a chave de recuperação: cole a do gerenciador de senhas (não aparece na tela). Confira a lista de nomes e confirme com `s`.
4. Suba o serviço. Na tela **Hub**, em **Chave de recuperação**, gere e verifique uma chave **nova** e guarde-a no gerenciador de senhas, no lugar da antiga. A antiga foi exposta na restauração e deixou de valer.
5. Na seção **Secrets e variáveis**, a lista **Secrets a rotacionar na origem** mostra os secrets que estavam no store. Troque cada valor em quem o emitiu (tokens de API: GitHub, provedores de nuvem...), grave o valor novo no hub e clique **Já rotacionei**. O valor antigo pode ter vazado junto com a máquina.
6. Os ambientes recebem os secrets no próximo pull (o restore incrementou o `config_rev`). `ctower hub sync` em cada um adianta. Confira a **Entrega aos ambientes**.
7. Opcional: os snapshots antigos na pasta continuam cifrados para a chave do hub perdida e para a recuperação exposta. Com a recuperação nova verificada, `cthubd secrets rotate-keys --hub` (serviço parado) apaga os que a chave atual não abre. Limpe também o histórico de versões e a lixeira da pasta sincronizada.

### Roteiro: perda de uma máquina de ambiente

O cache do ambiente (`secrets-cache.age`) é cifrado para a `env.key` dele, que estava na mesma máquina. Quem tiver a máquina tem os secrets que o hub entregou a ela.

1. No hub, **antes** de revogar, liste o que estava no cache: `cthubd secrets list --env <nome>` (as globais e as dos projetos atribuídos ao ambiente; só nomes). Sem o token, um ambiente que nunca enviou nada some da lista do hub.
2. `cthubd revoke-env <nome>`: corta a entrega (o pull passa a receber `401`) e apaga a chave pública do ambiente no hub.
3. Troque na origem os valores dos `secret` listados e grave os novos no hub. Os outros ambientes recebem os valores novos no próximo pull.
4. Na tela **Hub**, remova as atribuições do ambiente perdido.

## 5. Migrar da instalação atual (`ctowerd` com `hub = true`)

A instalação do #64 tem um `ctowerd` com `hub = true` (o hub antigo, na porta 7878 por padrão), o `hub.db` dele em `~/.local/share/ctower/`, os tokens de sync e os ambientes ligados a ele, cada um com os projetos que criou. A migração troca esse hub pelo `cthubd` (porta 7879) sem perder histórico nem tokens. O `ctowerd` da máquina do hub vira um ambiente comum, ligado ao `cthubd` local. Desenho na spec, §11.

### O que o `cthubd migrate` faz

`cthubd migrate --from <data_dir do ctowerd>` (o config do `ctowerd` vem de `CTOWER_CONFIG_DIR` ou `~/.config/ctower`; `--ctower-config <dir>` sobrepõe):

- **Recusa** com o `ctowerd` no ar (a porta do config dele, padrão 7878) ou com algo na porta do `cthubd`. Também recusa se o `cthubd` já tem um `hub.db`: com `--force`, o atual fica ao lado como `hub.db.pre-migrate-<AAAAMMDD-HHMM>`.
- **Copia o `hub.db`** com `VACUUM INTO` para `~/.local/share/cthub/hub.db`. O original não muda (abre só para leitura) e fica como backup. O `cthubd` aplica as migrações novas do esquema na cópia.
- **Mantém** `env`, `env_token` (hashes e `env_id`) e todo o histórico (work items, sessões, decisões, eventos, espelho do GitHub). Os tokens de sync dos outros ambientes continuam valendo, presos ao mesmo `env_id`, e o `seq` de cada um continua de onde o hub antigo parou.
- **Promove os projetos a origem** (cada um ganha um `rev`) e cria uma **atribuição** por `project_location` não removida, com o `repo_path` que o ambiente relatou. Inicializa o `config_rev` (e a `config_epoch`). As atribuições começam **pendentes** e viram **aplicadas** quando cada ambiente puxa a configuração e relata.
- **Cria o `config.toml` do `cthubd`** (se ainda não existe) a partir do config do `ctowerd`: `bind`, `hub_backup_dir` → `backup_dir`, `hub_backup_interval_hours` → `backup_interval_hours`, `hub_backup_keep` → `backup_keep`, e `gh_*`, `update_repo`, `update_ref`, se estiverem lá. `hub_backup_dir` vazio (o padrão antigo, `~/.local/share/ctower/hub-backups`) fica vazio: os snapshots novos vão para `~/.local/share/cthub/backups`, e os antigos ficam onde estão. Gera o token de UI do hub (`~/.config/cthub/ui.token`) e copia o `github.token` do `ctowerd`, se houver e o hub ainda não tiver um.
- **Liga o `ctowerd` local ao `cthubd`:** gera o token de sync dele, preso ao `env_id` que ele já usava (`~/.config/ctower/env_id`). O hub antigo gravava o ledger desse `ctowerd` em processo, com esse `env_id` e sem token, então o histórico dele continua sendo do mesmo ambiente, sem duplicar. O nome é o `env_name` do config, `--env-name` ou o nome da máquina. Grava o `hub.token` (`0600`), guarda o config como `config.toml.pre-cthub` e reescreve o config: sai `hub = true`, saem `hub_backup_*` e um `hub_url` antigo, e entra `hub_url = "http://127.0.0.1:7879"` no topo (e `env_name`, se faltava). Os comentários e as outras chaves ficam.

Tudo o que pode falhar roda antes de tocar nos arquivos finais: o `hub.db` novo é montado ao lado (`hub.db.migrate`) e só troca de nome no fim. Rodar de novo é seguro:

- já migrado, com o `ctowerd` convertido: `nada a fazer`;
- interrompido depois da troca do `hub.db` (o `ctowerd` ainda em `hub = true`): retoma, refazendo só a parte do `ctowerd` (com outro token). Antes, confere se o `hub.db` antigo está igual ao copiado (a migração guarda em `hub_meta` os envios de cada ambiente e as contagens e maiores ids de eventos, decisões, sessões, projetos e tokens). Se ele mudou (você voltou atrás e o hub antigo recebeu algo), recusa: retomar perderia o que ele recebeu;
- `--force`: refaz tudo a partir do `hub.db` antigo (para uma nova tentativa depois de voltar atrás). O `hub.db` do `cthubd` fica ao lado como `hub.db.pre-migrate-<data>`.

Se o config do `ctowerd` não tem `hub = true`, o comando migra o `hub.db` mas não mexe no `ctowerd`, com aviso.

### Roteiro

Ordem obrigatória: os outros ambientes primeiro, e na máquina do hub o `cthubd migrate` **antes** de atualizar o `ctowerd` (o novo recusa subir com `hub = true`, e o atualizador faria rollback). Use a mesma versão (a que traz o `cthubd`) em todas as máquinas.

**Janela segura:** do passo 3 até a conferência do passo 8, não use sessões na máquina do hub. Se for preciso voltar atrás depois do passo 6, o `ctower update --rollback` volta o `ledger.db` dessa máquina ao snapshot de antes da atualização, e o que as sessões gravarem nesse meio-tempo não chega ao hub antigo (veja "Voltar atrás"). Nos outros ambientes, as sessões podem seguir.

**Script:** na máquina do hub, os passos 2 a 6 rodam com `scripts/migrate-to-cthubd.sh` (depois do passo 1 nos outros ambientes):

```bash
~/projetos/control-tower/scripts/migrate-to-cthubd.sh --dry-run   # só mostra os comandos
~/projetos/control-tower/scripts/migrate-to-cthubd.sh
```

Ele roda os mesmos comandos e conferências descritos abaixo, na mesma ordem, e para no primeiro erro dizendo o passo (o caminho de volta é o "Voltar atrás"). Antes de parar o `ctowerd`, confere com `ctower update --check` que o `update_ref` traz versão nova (senão o passo 6 não subiria o `ctowerd`; aponte-o para um ref com o `cthubd`) e recusa com sessões vivas, salvo `--yes` (que também vai como `--force` ao `ctower update`). Repassa `--env-name` e `--force` ao `cthubd migrate`; `--repo` troca o clone (padrão `~/projetos/control-tower`). Rodar de novo é seguro: com o `ctowerd` já ligado ao `cthubd` local, pula os passos 3 e 4. No fim, mostra os passos 7 e 8, que continuam à mão, assim como o "Voltar atrás". Só Linux. Os passos à mão:

1. **Nos outros ambientes**, atualize o `ctowerd`:

   ```bash
   ctower update
   ctower hub sync          # ainda envia ao hub antigo (porta 7878)
   ```

   O ambiente novo continua enviando ao hub antigo. `/sync/config` dá `404` no hub antigo, o que ele trata como "hub antigo": os projetos locais continuam valendo, e `env.info.hub_config.legacy_hub` fica `true`.

2. **Na máquina do hub**, instale o `cthubd` sem subi-lo, do clone atualizado:

   ```bash
   git -C ~/projetos/control-tower pull
   bash ~/projetos/control-tower/scripts/provision/provision.sh --hub --skip-packages
   ```

   Com `hub = true` no config, o script instala o binário e a unidade, mas não sobe o `cthubd` nem mexe no `ctowerd`.

3. **Pare o `ctowerd`** e confira que parou. Parar o daemon encerra as sessões vivas dele, que voltam como interrompidas e podem ser retomadas depois; prefira um momento sem sessões (`ctower status`).

   ```bash
   systemctl --user stop ctowerd
   curl -s http://127.0.0.1:7878/healthz || echo parado
   ```

4. **Migre:**

   ```bash
   cthubd migrate --from ~/.local/share/ctower
   ```

   A saída mostra os projetos e atribuições criados, os tokens de sync preservados, o nome e o `env_id` do `ctowerd` local, os arquivos gravados e os próximos passos. Confira:

   ```bash
   grep hub_url ~/.config/ctower/config.toml             # hub_url = "http://127.0.0.1:7879"
   ls ~/.config/ctower/config.toml.pre-cthub ~/.local/share/cthub/hub.db
   cat ~/.config/cthub/config.toml                       # bind e backup_dir
   ```

5. **Suba o `cthubd`** e confira que o token do `ctowerd` local vale nele:

   ```bash
   systemctl --user enable --now cthubd
   curl -s http://127.0.0.1:7879/healthz                 # "role":"hub"
   curl -s -H "Authorization: Bearer $(cat ~/.config/ctower/hub.token)" \
        -H "X-Ctower-Env-Id: $(cat ~/.config/ctower/env_id)" \
        http://127.0.0.1:7879/sync/config                 # os projetos deste ambiente
   ```

6. **Atualize e suba o `ctowerd` desta máquina** (com `update_ref` numa versão que traz o `cthubd`):

   ```bash
   ctower update
   ctower hub sync          # sai com 0: puxou a configuração e enviou o outbox
   ```

   Use o `ctower update`, e não o `provision.sh`: ele guarda o binário anterior em `update/prev/` e o snapshot do `ledger.db`, que o `ctower update --rollback` usa para voltar atrás.

7. **Nos outros ambientes**, troque a porta do hub antigo em `hub_url` (`7878` por padrão; a `port` que o `ctowerd` do hub antigo usava, se era outra) por `7879` e reinicie. O `migrate-to-cthubd.sh` mostra no fim este `sed` já com as duas portas certas:

   ```bash
   OLD=7878   # a porta do hub antigo (a port do ~/.config/ctower/config.toml.pre-cthub na máquina do hub)
   sed -i -E "s#^(hub_url[[:space:]]*=[[:space:]]*[\"']https?://[^:/\"']+):$OLD(/?[\"'])#\1:7879\2#" ~/.config/ctower/config.toml
   grep '^hub_url' ~/.config/ctower/config.toml   # esperado: hub_url = "http://<máquina do hub>:7879"
   ctower restart
   ctower hub sync
   ```

8. **Ligue a UI ao hub** (Configurações → Hub, URL `http://<máquina do hub>:7879` e o conteúdo de `~/.config/cthub/ui.token`) e confira na tela **Hub**: os ambientes com 0 pendências, as atribuições **aplicadas** e a quarentena. Em cada ambiente, os projetos que o hub não atribuiu aparecem como "projeto local fora do hub".

### Primeiro pull em cada ambiente

No primeiro pull, o ambiente troca os projetos locais pelo cache vindo do hub:

- os projetos locais legados (`config_rev` nulo) que vieram em `projects` são casados por `owner/repo` e mantêm o `id` local, então o histórico local continua ligado a eles;
- os legados que o hub não atribuiu a este ambiente ganham `unassigned_at` e aparecem na UI como "projeto local fora do hub". Nada é apagado do disco (clone e worktrees ficam), e eles entram na poda (seção 4) só depois do ack do hub;
- o que estava no outbox de um projeto que o hub não conhece (ex.: criado num ambiente e nunca enviado) vai para a quarentena do hub. Cadastre o projeto no hub (e atribua) para reaplicar, ou descarte (`hub.quarantine.discard`).

### Voltar atrás

O `hub.db` antigo em `~/.local/share/ctower/` não muda em nenhum passo (a cópia o abre só para leitura; pode aparecer um `hub.db-shm` ao lado, que o SQLite recria e não altera os dados). Para voltar ao hub antigo:

1. Na máquina do hub, pare o `cthubd` e restaure o config do `ctowerd`:

   ```bash
   systemctl --user disable --now cthubd
   cp ~/.config/ctower/config.toml.pre-cthub ~/.config/ctower/config.toml
   ```

2. Se o `ctowerd` desta máquina **ainda não** foi atualizado (passo 6), suba-o: `systemctl --user start ctowerd`. Se já foi, volte o binário (e o `ledger.db`, se o esquema migrou) com `ctower update --rollback`, que reinicia o daemon antigo. Esse rollback devolve o `ledger.db` ao snapshot de antes do passo 6: as sessões e decisões gravadas nesta máquina depois dele saem do `ledger.db` em uso. Elas ficam na cópia `~/.local/share/ctower/ledger.db.pre-rollback-<AAAAMMDD-HHMM>` e, se já foram enviadas, no `hub.db` do `cthubd`, mas não chegam ao hub antigo. Recuperá-las é trabalho à mão (consultar essas cópias e registrar de novo o que importar); por isso a janela segura acima.
3. Nos ambientes que já apontam para `7879`, volte `hub_url` para a porta do hub antigo (`7878` por padrão) e rode `ctower restart`. O que eles enviaram ao `cthubd` depois da migração não está no `hub.db` antigo: rode `ctower hub resync` e `ctower hub sync` em cada um para reenviar. O rollback não desfaz o primeiro pull deles: os projetos que o `cthubd` não atribuiu continuam com `unassigned_at` e aparecem como "fora do hub" na UI do ambiente. Nada se perde (clones, worktrees e histórico ficam); só a lista de projetos do ambiente muda.
4. O que mudou no `cthubd` (`~/.local/share/cthub/hub.db`) fica lá. Para uma nova tentativa depois de usar o hub antigo, rode `cthubd migrate --from ~/.local/share/ctower --force` (o `hub.db` do `cthubd` fica ao lado como `hub.db.pre-migrate-<data>`). Sem `--force`, o comando recusa, porque o `hub.db` antigo mudou depois da primeira cópia.

## 6. Gestor de projetos

O gestor é uma sessão do Claude Code que lê o hub inteiro e propõe mudanças de prioridade e de status (spec `docs/superpowers/specs/2026-10-19-gestor-de-projetos.md`). Ele roda num ambiente escolhido, que precisa estar ligado ao hub (`hub_url` e `hub.token`) e ter o token de agente (`hub-agent.token`, seção 3, passo 4), que o hub entrega sozinho. `env.info.hub_config.agent_token` diz se o arquivo existe; sem ele, o `session.start_gestor` puxa a configuração antes de recusar.

- **Sessão:** `session.start_gestor { prompt, scope, model?, effort?, mode?, cols?, rows? }` no `/ws` do ambiente. `scope` pode ser `{ kind: "portfolio" }`, `{ kind: "project", owner, repo }` ou `{ kind: "health" }` e só orienta o prompt. Sem hub ou sem token de agente, o início é recusado com a mensagem de como resolver.
- **Pasta:** `gestor_dir` no `config.toml` do ambiente (padrão `~/.local/share/ctower/gestor`, criada com 0700). Todas as sessões do gestor usam a mesma pasta, para a retomada funcionar. A pasta não é repositório: o gestor usa `gh ... -R owner/repo`.
- **Modelagem:** as sessões são do projeto sentinela `_ctower/gestor` (work item `#0`), que existe nos dois bancos e fica fora das listas, do sync do GitHub, do ranking e da saúde. As decisões do gestor ficam nesse work item.
- **Secrets:** a sessão do gestor recebe só os secrets e variáveis **globais** do hub, nunca os de um projeto (ela não está presa a um repositório). O mascaramento na saída e no transcript segue a mesma regra das outras sessões.
- **Ferramentas:** o MCP da sessão traz `portfolio_overview`, `portfolio_project`, `portfolio_work_item`, `portfolio_ranking`, `portfolio_health`, `portfolio_list_decisions`, `portfolio_list_proposals` e `portfolio_propose` (prioridade, status ou modelo e esforço da issue). O `ctowerd` repassa cada uma a `/agent/v1/*`, e o agente nunca vê o token. `ledger_set_status` não existe no gestor, e `ledger_list_decisions` só tem o escopo `work_item`.
- **Limites:** vão fixos no system prompt (`--append-system-prompt`, inclusive na retomada). O hook aplica o perfil `gestor` (`CTOWER_SESSION_KIND=gestor`):
  - **bloqueia** `git commit` e `git push`, a escrita em PRs, issues existentes, labels, milestones e repositórios, a `gh api` com método diferente de `GET`, e a leitura de arquivos de token e de secrets (`env.key`, `secrets-cache.age`, `secrets.age`, `secrets.key` e os snapshots `secrets-<data>.age`);
  - **pede confirmação** no terminal (`permissionDecision: "ask"`) para `gh issue create` e para ligar sub-issues;
  - nos projetos Jira do portfólio, lê pelo jira-cli, pede confirmação para `jira issue create`/`jira epic create` e bloqueia transição, edição e comentário (`jira issue move|edit|comment`...).
- **Projetos GitLab:** o `issue_view` é o `glab issue view <n> -R grupo/projeto` com o comando de credencial da conexão. O gestor lê, pede confirmação para criar issue e não edita nem comenta issues, nem escreve em MRs.
- **Projetos Jira:** `portfolio_overview` e `portfolio_project` trazem `tracker` e `issue_view`, o comando para ler uma issue (`gh issue view <n> -R owner/repo`, ou o jira-cli com o comando de credencial da conexão do projeto), e os itens vêm com `ref` (`owner/repo#n` ou `PROJ-n`).

## 7. Segurança

| Token | Dá acesso a |
|---|---|
| UI do hub (`~/.config/cthub/ui.token`) | `/ws` do hub |
| Sync, um por ambiente (`cthubd add-env`) | `/sync/push`, `/sync/config`, `/sync/done`, `/sync/query/decisions` e `/sync/channel`, só dos projetos atribuídos ao seu `env_id` |
| Agente, um por ambiente (`cthubd agent-token`) | `/agent/v1/*` (leitura do hub inteiro), preso ao `env_id` do token de sync do mesmo ambiente |
| UI do ambiente (`~/.config/ctower/ui.token`) | `/ws`, `/hub/sync` e `/secrets/rotate-env-key` do ambiente |
| Sessão (`CTOWER_SESSION_TOKEN`, só em memória no `ctowerd`) | `POST /session/secret` (`ctower secret get`, #165) e `POST /session/secrets` (`ctower secret list`, #454) do ambiente |
| Hook/MCP (`~/.config/ctower/hook.token`) | `/hooks` e `/mcp` do ambiente |
| Chave VAPID (`~/.config/cthub/vapid.key`) | assinar a Web Push do hub (não abre rota nenhuma) |

"O gestor não aprova as próprias propostas" é uma garantia do protocolo (nenhuma ferramenta nem rota de agente decide), não do sistema operacional. A sessão roda com o mesmo usuário do `ctowerd` e consegue ler os arquivos de token. Na máquina única, isso inclui `~/.config/cthub/ui.token`, que abre o `/ws` do hub. O hook bloqueia essa leitura, mas é uma barreira contra erro. Para isolamento de verdade, rode o `cthubd` com outro usuário do sistema.

O transporte entre máquinas é o Tailscale (WireGuard), sem TLS próprio nesta fase. Escutar fora de `127.0.0.1` exige `bind` explícito. Na LAN (ambientes em outras máquinas, #252), o sync e o `/ws` vão em HTTP e os tokens passam em claro: só numa rede doméstica confiável. A PWA no celular vai por um proxy HTTPS na frente do loopback, com o `cthubd` sem `bind`: [`docs/acesso-remoto.md`](acesso-remoto.md) (endurecimento, privacidade e a relação com o #252). Secrets ficam para a #171.
