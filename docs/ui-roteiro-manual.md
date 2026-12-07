# Roteiro de teste manual da UI (Windows)

Valida de ponta a ponta o que os testes automatizados não alcançam: WebView2, notificações do Windows, WSL de verdade e o Claude Code real. Leva uns 20 minutos.

Anote o resultado de cada passo (ok / falhou + o que apareceu) e cole no PR.

## Pré-requisitos

- Distro `control-tower` provisionada (`scripts/provision/provision.sh`), com `ctowerd` ativo: `wsl -d control-tower -- systemctl --user is-active ctowerd` responde `active`.
- `gh auth status` ok dentro da distro, o ambiente ligado a um hub (`cthubd`, `docs/hub.md`) e pelo menos um projeto atribuído a ele (pode ser feito no passo 3).
- Uma issue aberta de teste no repositório do projeto (ex.: "Teste manual da UI").

## 1. Instalar

1. Baixe o instalador da release mais recente (ou, para um PR `develop → main`, o artefato `control-tower-windows` da execução do workflow **ui**, se gerado). Com o app já instalado numa versão com updater, use o passo 11.6.
2. Rode o instalador `Control Tower_*_x64-setup.exe` (instalação por usuário, sem admin). O Windows SmartScreen pode avisar por falta de assinatura: "Mais informações → Executar assim mesmo".
3. **Esperado:** o app abre na **Sala de controle**.

## 2. Conectar

1. Com a distro desligada (`wsl --terminate control-tower`), abra o app.
2. **Esperado:** em poucos segundos a lateral mostra `control-tower (WSL)` com bolinha verde e "conectado · N sessões". O app subiu a distro sozinho (`wsl --exec true`).
3. Em **Configurações → Ambientes**, o token aparece como "lido da distro control-tower" (nunca o valor).
4. Em `%APPDATA%\ai.deep-ion.control-tower\envs.json`, confira que **não** há token gravado para o ambiente WSL.

## 3. Projeto e início de sessão

1. Se não houver projeto: configure o hub em **Configurações → Hub** e, em **Projetos**, **+ Novo projeto** pela URL do GitHub; depois **⋯ → Atribuir a ambiente** na linha do projeto (passos 9.2 a 9.6). Clique em **Buscar issues agora** no topo.
2. Vá em **Projetos** (barra de atividades). **Esperado:** o índice de projetos (não mais o primeiro projeto): uma linha por projeto, na ordem de prioridade do hub (`#1`, `#2`…), com o estado (atribuição com erro ou pendente, ou ambientes e sincronização), as sessões (em execução e aguardando), os ambientes atribuídos e a saúde (críticos e avisos, ou "sem riscos"), e à direita **⚙** (a aba **Configurações** do projeto) e **⋯** (Abrir, Configurações, Atribuir a ambiente, Sessão de planejamento, Abrir no GitHub/GitLab/Jira; o mesmo menu do botão direito na linha e da Sala de controle). Clique no projeto. **Esperado:** abre a aba do projeto, com a trilha **Projetos › <projeto>** no topo do painel lateral (no lugar do antigo seletor), e abaixo do título, as abas **Visão geral · Itens · Sessões · Configurações**, com **Itens** ativa; a árvore mostra os épicos com as sub-issues e as issues avulsas, cada uma com o status escrito.
3. Clique **▶ Iniciar** na issue de teste. **Esperado:** painel com a branch (`feat/<n>-...`), o worktree em `<raiz>/<projeto>/feat__<n>-...` e o prompt preenchido pelo template.
4. Clique **▶ Iniciar sessão**. **Esperado:** abre a aba do terminal com o Claude Code rodando no worktree.
5. Índice e abas (#16): na aba do projeto, clique **Projetos** na trilha (ou o ícone **Projetos** da barra de atividades). **Esperado:** volta ao índice, e a aba do projeto continua na faixa de abas; clicar nela volta ao projeto como estava. Abra outro projeto pelo índice. **Esperado:** abre noutra aba; abrir de novo um projeto já aberto (pelo índice, pela paleta ou pela Sala de controle) só ativa a aba dele. Com o índice na tela, clicar de novo em **Projetos** recolhe ou mostra o painel lateral.
6. No índice, digite parte do nome (ou de `owner/repo`) em **Filtrar projetos**. **Esperado:** só as linhas que casam; sem nenhuma, "Nenhum projeto com …". **+ Novo projeto** abre o formulário de cadastro no próprio índice (só no desktop, com o hub conectado).
7. Prioridade entre projetos: arraste um projeto para a metade de baixo de outro, ou foque a linha e tecle **Alt+↑**/**Alt+↓**. **Esperado:** "… desceu/subiu na ordem dos projetos." e a lista (e os `#n`) muda de ordem. Na PWA (só leitura) as linhas não arrastam e Alt+↑/↓ não faz nada.
8. Sem hub (hub fora do ar ou sem conexão): abra **Projetos**. **Esperado:** o aviso "Hub fora do ar: cada ambiente mostra os próprios projetos…", os projetos agrupados por ambiente (com a sincronização do ambiente e as sessões), sem **⚙**, sem **+ Novo projeto** e sem reordenar; clicar abre o projeto pelos dados locais daquele ambiente. Sem nenhum projeto, "Nenhum projeto cadastrado…" e **Configurar o hub**.
9. Só minhas (#151). Num projeto (GitHub ou Jira) já sincronizado, com issues atribuídas a você e a outras pessoas, abra a aba **Itens**. **Esperado:** abaixo da busca, **Só minhas**. Marque. **Esperado:** só as issues atribuídas ao usuário da credencial do sync (o login do token no GitHub, o `jira me` do ambiente de sync no Jira); um épico aparece se ele ou uma filha for sua, expandido e só com as filhas suas; sem nenhuma, "Nada casa com a busca e os filtros…". Troque para **Quadro**. **Esperado:** os mesmos cards; o card do épico só se o próprio épico for seu. Repita pela visão do hub e com o hub fora (visão local). Num projeto que ainda não sincronizou (ou com o `jira me` falhando), **Só minhas** aparece desabilitado, com a dica de que o seu usuário no rastreador ainda não é conhecido.

## 4. Responder permissão

1. No terminal, peça ao Claude algo que exija permissão (ex.: "rode `ls` no diretório").
2. **Esperado:** a Sala de controle mostra a linha **Permissão** na lista "Precisa de você", com "Bash: ls …", e, no chip **pede você**, o tile com o selo "aguardando você". Abaixo do console, a faixa mostra a mesma ferramenta, "terminal em 1:59" contando e **Negar**, **Sempre nesta sessão**, **Permitir** e **Responder no terminal**. O menu do Claude Code ainda não aparece no xterm.
3. Clique **Permitir**. **Esperado:** a faixa some, o agente roda o comando e o selo volta a "rodando".
4. Peça outro comando e clique **Sempre nesta sessão**. Peça o mesmo comando de novo. **Esperado:** na segunda vez não há pedido.
5. Peça outro comando e clique **Responder no terminal**. **Esperado:** a faixa some, o foco vai para o console e o menu do Claude Code aparece no xterm; responda nele.
6. Peça outro comando e não responda. **Esperado:** depois de 2 min a faixa some sozinha e o menu aparece no xterm. Com o app fechado, o menu aparece na hora.
7. Barra de status: com a sessão ativa, **Esperado:** "Contexto N% · Xk/200k", atualizado ao fim de cada resposta. Com o statusline do Control Tower no ambiente (#110), a janela é a real da sessão (ex.: "Xk/1M" num modelo de 1M sem `[1m]` no alias).
8. Redimensione a janela. **Esperado:** o terminal acompanha o tamanho, sem quebrar o desenho do Claude Code.

## 5. Queda do daemon e reconexão

1. Com a aba do terminal aberta, rode no PowerShell: `wsl -d control-tower -- systemctl --user restart ctowerd` (se pedir `--force`, use `ctower restart --force` dentro da distro).
2. **Esperado:** a lateral mostra "desconectado"; a faixa mostra o cartão **Ambiente**; notificação "Ambiente desconectado" (se a janela estiver minimizada, ainda assim aparece).
3. **Esperado:** em até ~30 s o app reconecta sozinho. Como o daemon reiniciou, a sessão vira **interrompida**: a aba mostra a mensagem de encerramento e a **Recuperação** ganha o contador.
4. Repita derrubando só a rede (ex.: `wsl --shutdown` e reabrir): o comportamento de reconexão deve ser o mesmo, sem saída duplicada no terminal.

## 6. Recuperar

1. Feche e reabra o app. **Esperado:** a tela **Recuperação** abre sozinha.
2. Confira o cartão: branch, worktree, "Transcript: original" ou "restaurável do backup", `git status` do worktree.
3. **Esperado:** o cartão **Últimas linhas** mostra o fim da conversa (você, agente, ferramenta), com "do backup" se o original se perdeu.
4. Edite o prompt de retomada e clique **Retomar**. **Esperado:** nova aba com a mesma conversa do Claude (`--resume`) no mesmo worktree.
5. Com outra sessão interrompida, clique **Descartar**. **Esperado:** uma confirmação avisa que a conversa não será retomada e oferece **Não mexer no item** (marcado), **Marcar o item como concluído** e **Voltar o item para o backlog** (estes dois só com o hub no ar). Confirmado, ela sai de **Interrompidas** e aparece em **Descartadas recentemente**; aberta, mostra as últimas linhas e só **Recomeçar com nota**. O status do item só muda se você escolheu.
6. Descartar fora da Recuperação (#138). Com sessões interrompidas, confira **Descartar** ao lado de **Recuperar** no cartão "Interrompida" da Sala de controle, ao lado de **Abrir na Recuperação** na aba **Sessões** do projeto, em **descartar** na lista de sessões do painel do item e no comando "Descartar: …" da paleta (buscando "descartar"). **Esperado:** a mesma confirmação em todos; depois de confirmar, a sessão some da faixa, das listas e do contador da barra de atividades.
7. **Descartar todas** (ícone de lixeira no painel da Recuperação). **Esperado:** descarta só as interrompidas do ambiente da sessão selecionada e, antes de fechar, mostra o resultado de cada uma ("descartada" ou o erro).

## 7. Revisar

1. Peça ao Claude para registrar uma decisão (`ledger_record_decision`) sem você orientar, abrir o PR para `develop` e então pare a sessão.
2. Clique **Buscar issues agora**. **Esperado:** o item aparece em **Em revisão** no rodapé, com "1 decisão pendente".
3. Abra a **Revisão**: o cartão "autônoma" com contexto, decisão e consequências. **Abrir PR #n** abre o navegador no PR.
4. **Comentar no PR**: o campo vem com a decisão em Markdown. Edite e **Enviar comentário**. **Esperado:** "Comentário publicado no PR" com **Ver no GitHub**, e o comentário está no PR.
5. Com duas decisões pendentes, clique **Revisada** numa. **Esperado:** só ela sai da lista. **Marcar 1 como revisada** marca a outra; "Nenhuma decisão pendente."
6. Num épico com decisões nas sub-issues, filtre **Revisadas** ou **Orientadas**. **Esperado:** as das sub-issues aparecem com "sub-issue #n".

## 8. Encerrar e preferências

1. Num terminal com sessão viva, **Encerrar sessão → Confirmar**. **Esperado:** a aba mostra "sessão encerrada (sinal)" e para de aceitar teclado; nenhuma notificação de erro (encerrar não é erro).
2. Numa sessão do Claude Code, digite `/exit`. **Esperado:** a aba mostra "sessão encerrada (código 0)" e fecha sozinha cerca de 1 s depois, mesmo em split ou em segundo plano; a sessão continua na Projetos como encerrada. Repita teclando algo logo após o `/exit`: a aba fica. Com **Configurações → Terminal → Fechar a aba quando a sessão sair sem erro** desmarcado, a aba também fica. Saída com erro (código ≠ 0), por sinal ou interrompida mantém a aba aberta com a mensagem.
3. Em **Configurações → Notificações**, desmarque "Sessão aguardando você" e repita o passo 4.2. **Esperado:** sem notificação.
4. **Abrir no VS Code** (barra do terminal) abre o VS Code conectado à distro no worktree.

## 9. Hub (plano de controle)

Pré-requisito: um `cthubd` no ar (`docs/hub.md`, seção 1) com a conexão `github` resolvendo o token do GitHub (por padrão, o `gh auth token` da máquina do hub; veja "Conexões" em `docs/hub.md`), e dois ambientes ligados a ele (`cthubd add-env` + `ctower hub set-token`), os dois cadastrados em **Configurações → Ambientes**. Tenha à mão o token de UI do hub (`~/.config/cthub/ui.token` na máquina do hub).

1. Antes de configurar o hub na UI. **Esperado:** a faixa "Conexão com o hub não configurada" com o botão **Configurar o hub**; a lateral mostra **Hub · conexão não configurada**. Na lateral, cada ambiente mostra "configuração rev N · há …" (ou "ambiente não ligado a um hub", em vermelho, num ambiente sem `hub_url`).
2. Em **Configurações → Hub**, **Configurar hub**: URL `http://<máquina do hub>:7879` e o token de UI do hub; **Salvar hub**. **Esperado:** estado "conectado" e a linha "cthubd X · protocolo 1.0 · configuração rev N"; o token aparece só como "•••• definido" (em **Editar conexão** o campo vem vazio). As conexões em **Configurações → Ambientes** não mudam.
3. Abra a tela **Hub**. **Esperado:** versão, revisão da configuração e o último snapshot; **Avisos** lista o que o `hub.status` trouxer (ex.: com `backup_dir` no mesmo disco do `hub.db`, "backup no mesmo disco"); o menu **Hub** mostra o número de avisos e a Sala de controle mostra os mesmos avisos na faixa **Precisa de você**, com **Ver hub**. Em **Hub › Conexões**, a nota diz que o token do GitHub do hub vem da conexão `github`; não há mais a seção **Token do GitHub** (#263).
4. **+ Novo projeto** no índice de **Projetos** (o mesmo formulário que abrem o **+** de **Projetos** na lateral da Sala de controle e `>novo projeto` na paleta) com a URL de um repositório de teste (`https://github.com/<owner>/<repo>`), sem mais nada. **Esperado:** "… cadastrado no hub"; o projeto aparece com base `develop` e protegidas `develop, main, master`. Repita com uma URL inválida ou uma base que não existe. **Esperado:** a mensagem do hub em vermelho, com o formulário aberto.
5. No índice de **Projetos**, **⚙** na linha do projeto (abre a aba **Configurações** do projeto, o único lugar de configurá-lo desde a #18: o Hub não tem mais **Projetos e atribuições**, e o grupo **Cadastro** fica só com **Ambientes**). **Editar** o projeto, troque as protegidas e **Salvar projeto**. **Esperado:** a lista atualiza; num ambiente atribuído, a revisão da configuração na lateral sobe em até ~1 min.
6. Em **Configurações › Ambientes e atribuições**, **+ Atribuir a um ambiente** (ou **⋯ → Atribuir a ambiente** no índice, `>atribuir <repo>` na paleta, ou o aviso "Atribuir a um ambiente" da tela do projeto: todos abrem esta seção com o formulário aberto, uma vez por pedido): escolha um ambiente e deixe o caminho vazio. **Esperado:** a atribuição aparece como **pendente** e vira **aplicada** depois do pull e do clone no ambiente (alguns segundos a 1 min); em **Ambientes** da tela Hub, a linha do ambiente lista o projeto. Atribua a outro ambiente um caminho que não é clone do repositório (ex.: um diretório com outro repo). **Esperado:** **com erro: …** com a mensagem do ambiente. A mensagem só aparece no estado de erro.
7. Abra o projeto pelo índice de **Projetos** (ou pela lateral da Sala de controle). **Esperado:** a aba do projeto, com a trilha **Projetos › <projeto>** e o selo **visão do hub**; com o projeto atribuído aos dois ambientes, **Iniciar em** lista primeiro os aplicados (os outros com "· pendente"/"· com erro"). **▶ Iniciar** numa issue sobe a sessão no ambiente escolhido; terminal, sessões e Recuperação continuam por ambiente.
7a. Abas do projeto (#17). Clique **Visão geral**. **Esperado:** a aba de editor passa a "<repo> · Visão geral" (a mesma aba, sem abrir outra), com o estado, a sincronização, as atribuições (**Gerenciar** leva a Configurações › Ambientes e atribuições) e as sessões vivas com **Abrir terminal**. Clique **Sessões**. **Esperado:** um cartão por ambiente com as **Vivas**, as **Interrompidas** (**Abrir na Recuperação**) e as **Encerradas com erro (últimas 24 h)**; um ambiente que só o hub conhece aparece "só pelo hub", sem botões. Clique **Configurações do projeto** no cabeçalho. **Esperado:** a aba **Configurações** do próprio projeto (não o Hub), com o índice **Geral · Repositório e rastreador · Ambientes e atribuições · Regras do agente · Secrets e variáveis · Docs · Zona de perigo**; cada seção troca o título da aba ("<repo> · Configurações › Docs"). Na paleta, `>projeto sessões <repo>` e `>regras <repo>` abrem a aba e a seção. Feche e reabra pelo atalho de antes (lateral, Sala de controle): cai em **Itens**, como antes. Na PWA, abra `/?go=project&project=<owner>/<repo>&view=settings&section=rules`. **Esperado:** o projeto direto em Configurações › Regras do agente, só leitura; no índice, **Secrets e variáveis**, **Limpeza** e **Zona de perigo** aparecem desabilitados com "Secrets, limpeza e exclusão do projeto no app desktop", e **Editar** em **Geral** fica desabilitado com "Cadastro e edição no app desktop" (#26).
7b. Visão geral do projeto (#19). Ainda em **Visão geral**, com um item do projeto **bloqueado** há mais de 2 dias (limiar `blocked_days` do `[health]` do `cthubd`). **Esperado:** o cartão **Saúde · 1 sinal** lista o item com "bloqueado", a medida e o limiar, só deste projeto (os informativos e os de outros projetos ficam em Hub › Saúde, pelo **Ver no Hub**); clicar no número abre o item. No cartão **Buscar issues**, a linha diz por qual ambiente ("Só este projeto, pelo ambiente WSL."; num projeto Jira, o ambiente de sync). Clique **Buscar issues agora**. **Esperado:** "Buscando issues…" e depois "Sincronizado por WSL: N issues, M PRs…", ou o erro do ambiente como alerta; só este projeto é buscado (o **Buscar issues agora** da barra de título continua buscando em todos os ambientes). Clique **Gestor deste projeto**. **Esperado:** o diálogo do gestor já com o escopo **Um projeto** neste projeto e o prompt com "Foco: <owner>/<repo>."; **▶ Iniciar gestor** abre o terminal. Na PWA, a Visão geral mostra a saúde e as sessões vivas do gestor deste projeto; **Buscar issues agora** e o botão de iniciar o gestor aparecem desabilitados, com "Buscar issues fica no app desktop" e "Iniciar o gestor fica no app desktop" (#26). Com o hub fora (projeto local), só o cartão **Buscar issues**, no ambiente.
7c. Endereços antigos (#18). Na paleta, digite `hub projetos` (ou `atribuições`). **Esperado:** **Hub › Projetos e atribuições** ainda aparece e abre o índice de **Projetos**. Na PWA, abra `/?go=hub:projects&project=<owner>/<repo>`. **Esperado:** a aba do projeto em **Configurações**; sem `project`, o índice. Na **Visão geral** do Hub, **Abrir** de um projeto Jira em **Sync dos projetos Jira** e **Ambiente de sync** num sinal "rastreador sem sync" abrem **Configurações › Repositório e rastreador** do projeto; no modal de início, **Regras do projeto ›** abre **Configurações › Regras do agente**.
8. Com uma sessão viva no projeto, **Remover** a atribuição desse ambiente. **Esperado:** o hub pede confirmação listando as sessões vivas ("não encerra as sessões"); **Remover mesmo assim** remove, e a sessão continua rodando. Em **Configurações → Projetos** desse ambiente, depois do pull, o projeto sai da tabela e aparece em **Fora do hub** como "atribuição removida há …", com o caminho do clone para limpar à mão.
9. **Excluir** o projeto (**Configurações › Zona de perigo**). **Esperado:** a confirmação lista o impacto que o hub informa (atribuições ativas, sessões vivas) e os secrets do projeto; confirmar exclui num clique, volta ao índice de **Projetos** e mostra lá o caminho do snapshot `hub-…-pre-delete.db`. Se algo mudar entre abrir e confirmar, o hub recusa e **Excluir mesmo assim** aparece.
10. Quarentena: num ambiente com sessões de um projeto que não está no hub (ex.: depois do passo 9, ou um projeto local legado), rode `ctower hub resync` e `ctower hub sync`. **Esperado:** em **Quarentena**, o projeto com as linhas por ambiente e um aviso em **Avisos**. **Cadastrar projeto** abre o índice de **Projetos** com o formulário e a URL preenchida (cadastrar reaplica as linhas; voltar à aba depois de **Cancelar** não reabre o formulário); **Descartar → Descartar linhas** descarta e o aviso some.
11. Pare o hub (`systemctl --user stop cthubd`). **Esperado:** em até ~15 s, a faixa "hub indisponível: visão parcial", a lateral **Hub · indisponível há …**, o cartão **Hub indisponível** na faixa de atenção e, na tela Hub, "Hub indisponível: cadastro, atribuições e a visão consolidada voltam quando ele responder". Sessões e terminais seguem; iniciar sessão num projeto atribuído continua funcionando (a tela Projeto volta aos dados locais, e o índice de **Projetos** lista os projetos de cada ambiente, sem a ordem de prioridade); na lateral, "configuração rev N · há … · pull falhou" e "hub: N pendentes · falhou há …".
12. Suba o hub de novo. **Esperado:** o aviso some sozinho, a visão do hub volta e as pendências voltam a 0 em até alguns minutos (backoff de até 5 min).
13. Em **Configurações → Hub**, **Remover conexão**. **Esperado:** estado "não configurado", a tela Hub pede a configuração e as telas dos ambientes seguem funcionando.

## 10. Console (terminal embutido)

1. Abra três sessões (de preferência já com saída longa) e troque entre as abas sem digitar nada. **Esperado:** cada aba aparece no tamanho da janela, sem texto embaralhado nem linhas cortadas; o Claude Code redesenha a tela inteira ao aparecer a primeira vez.
2. Feche o app com sessões vivas, abra de novo e reabra as abas. **Esperado:** o histórico aparece no tamanho certo.
3. Peça ao Claude um link (ex.: "mostre o link do PR"). **Esperado:** clique simples não abre; Ctrl+clique abre no navegador, sem alerta. Vale para links OSC 8 e para URLs em texto puro. Clique direito sobre o link copia o endereço.
4. Selecione texto com o mouse (Shift+arrastar, se o Claude Code estiver capturando o mouse) e tecle Ctrl+C. **Esperado:** o texto vai para a área de transferência e a sessão não recebe ^C. Sem seleção, Ctrl+C interrompe como antes. Ctrl+Shift+C também copia.
5. Copie várias linhas de outro programa e tecle Ctrl+V (ou Ctrl+Shift+V, ou clique direito sem seleção). **Esperado:** cola tudo no prompt sem enviar.
6. No prompt do Claude Code, tecle Ctrl+Enter e Shift+Enter. **Esperado:** quebra a linha sem enviar a mensagem.
7. Tecle Ctrl+F. **Esperado:** abre a barra de busca sobre o terminal; Enter e Shift+Enter vão para a próxima e a anterior; o contador mostra "n de N"; **Aa** diferencia maiúsculas; Esc fecha e devolve o foco ao terminal.
8. Tecle Ctrl+= algumas vezes, depois Ctrl+- e Ctrl+0. **Esperado:** a fonte cresce e diminui em todas as abas, o Claude Code se redesenha no novo tamanho, e Ctrl+0 volta ao tamanho das Configurações.
9. Em **Configurações → Terminal**, troque a fonte (ex.: `'Cascadia Code', monospace`) e o tamanho, depois salve. **Esperado:** os terminais abertos mudam na hora, e a escolha continua valendo depois de reabrir o app. Cores ANSI (diff, erros) aparecem com a paleta do app, e emojis e símbolos do Claude Code não desalinham as colunas.
10. Com várias sessões vivas, peça uma saída longa (ex.: `git log -p` de um repositório grande) e role o histórico. **Esperado:** a UI não trava e as outras abas continuam respondendo; a rolagem é fluida (renderizador WebGL). Se o WebGL falhar (driver), o console continua funcionando com o renderizador padrão.

### 10.1 Shell livre no worktree (#423)

Rode no Windows (WSL) e no macOS com o Mac mini remoto.

1. Numa sessão viva de uma issue, clique **Abrir shell no worktree** (ícone `>_`) no cabeçalho do painel. **Esperado:** abre a aba **Shell · #n** com o prompt do seu shell de login (o Oh My Zsh, se você usa), na pasta do worktree. O cabeçalho mostra só a pasta, o programa (`zsh`) e a duração, com Buscar, Abrir no VS Code, dividir e **Fechar shell**. Na árvore, `zsh · #n` aparece logo abaixo da linha da sessão do item.
2. Rode `env | grep CTOWER`. **Esperado:** nada (o shell não recebe as variáveis do Control Tower).
3. Volte à aba da sessão, **Dividir à direita** com o shell. **Esperado:** o agente à esquerda e o shell à direita, cada um no tamanho da coluna; os dois aceitam digitação.
4. Tecle Ctrl+Shift+` com o foco no console e, depois, use a paleta (**Shell: novo no worktree da sessão ativa**). **Esperado:** cada vez abre um shell novo, em aba própria. Na tela Projeto, no detalhe do item, **Abrir shell no worktree** faz o mesmo.
5. Feche o app (ou recarregue a UI) com o shell aberto e reabra. **Esperado:** a árvore lista o shell vivo; o clique reabre a aba com o histórico.
6. No shell, rode `sleep 100` e clique no × da aba. **Esperado:** a confirmação "Há um comando rodando no shell. Fechar encerra o processo."; **Cancelar** mantém o shell, **Fechar** encerra e fecha a aba. Sem comando rodando, o × fecha direto.
7. No shell, digite `exit 3`. **Esperado:** a aba mostra "shell encerrado (código 3)", com **Abrir novo shell** e **Fechar**; o shell some da árvore.
8. Na sessão do projeto (#0), abra um shell. **Esperado:** a aba é **Shell · sessão do projeto**, a pasta é o clone principal e o cabeçalho avisa **clone principal**.
9. Abra shells até passar de 8 no ambiente. **Esperado:** o nono é recusado com a mensagem do limite, no topo da tela Terminal.
10. Na PWA (#205), abra uma sessão. **Esperado:** nenhum ponto de entrada do shell aparece (botão, paleta, tela Projeto).

### 10.2 Ações do console (#424)

Rode no Windows (WSL) e no macOS com o Mac mini remoto.

1. Numa sessão viva de uma issue, abra o menu **⋯** (Mais ações) do cabeçalho. **Esperado:** Abrir issue no GitHub, Abrir PR, Abrir item no projeto, Abrir no VS Code (desabilitado fora do WSL) e Reiniciar. Com **Dividir à direita**, os dois cabeçalhos cabem sem quebrar a linha dos botões.
2. Clique **Abrir issue no GitHub**. **Esperado:** abre `https://github.com/<owner>/<repo>/issues/<n>` no navegador (no projeto Jira, a issue no Jira).
3. Na sessão do projeto (#0), abra o **⋯**. **Esperado:** **Abrir repositório no GitHub** no lugar de Abrir issue, sem Abrir PR nem Abrir item no projeto. No gestor, só Revisar decisões do gestor e Reiniciar.
4. **Retomar uma sessão encerrada:** numa sessão de issue, digite `/exit` no Claude Code (ou encerre pelo botão). Divida à direita com outra sessão antes, deixando a encerrada numa das colunas. **Esperado:** o cabeçalho da encerrada mostra **Retomar**; o clique, sem modal, abre a conversa de volta (`claude --resume`) com o mesmo modelo e modo, na mesma aba (mesma posição na faixa) e na mesma coluna; a outra coluna não muda.
5. Retome uma sessão cujo transcript foi apagado (apague o `.jsonl` e o backup). **Esperado:** o erro do daemon aparece no cabeçalho com **Abrir Recuperação**, que leva à tela Recuperação.
6. **Reiniciar a sessão viva:** **⋯ → Reiniciar**. **Esperado:** a confirmação "Reiniciar encerra o processo atual do agente…"; **Continuar** abre a modal de início com o template do tipo (issue, épico ou projeto), o modelo e o modo da sessão anterior, e o aviso de que a atual será encerrada. **Cancelar** na modal não mata nada. **Iniciar sessão** encerra a antiga e a nova ocupa a mesma aba e coluna. No gestor, a modal é a do gestor (mesmo ambiente e escopo) e chama `session.start_gestor`.
7. **Reiniciar a sessão encerrada:** **⋯ → Reiniciar** abre a modal direto, sem confirmação; a nova sessão fica na aba da antiga.
8. Com a sessão ativa, abra a paleta (Ctrl+K / ⌘K) e digite `Sessão:`. **Esperado:** Sessão: Retomar (só na encerrada), Sessão: Abrir issue no GitHub, Sessão: Abrir PR, Sessão: Reiniciar…, aplicadas à sessão ativa; na tela Terminal fechada (outra aba ativa), elas não aparecem.

### 10.3 Prompts prontos (#425)

Rode no Windows (WSL) e no macOS com o Mac mini remoto.

1. Em **Configurações › Sessões › Prompts prontos**, confira os cinco padrões (Continuar, Rodar os testes e corrigir, Registrar as decisões no ledger, Abrir o PR, Resumir o estado atual). Adicione um prompt **Duas linhas** com o texto abaixo e clique **Salvar prompts**:

   ```
   Leia a issue {{key}} de novo.
   Depois diga em uma frase o que falta na branch {{branch}}.
   ```

2. **Mandar um prompt de várias linhas:** numa sessão viva de issue, com o Claude Code parado no prompt, clique no botão **Enviar prompt pronto** (avião de papel) do cabeçalho e escolha **Duas linhas**. **Esperado:** as duas linhas chegam juntas na caixa de entrada do Claude Code, com `{{key}}` e `{{branch}}` trocados pelos da issue, e só então o Enter envia (uma mensagem só, não duas); o foco volta ao console.
3. Repita com **Continuar** e com **Rodar os testes e corrigir** pela paleta (`Sessão: Enviar prompt — …`). **Esperado:** o mesmo, aplicado à sessão ativa.
4. Peça ao agente algo que exija permissão (ex.: um `git push`) e, com a faixa **Permissão** aberta, abra o menu de prompts. **Esperado:** o aviso "O agente está esperando a resposta do pedido de permissão…", os prompts desabilitados e nada enviado; na paleta, os `Sessão: Enviar prompt — …` somem até o pedido ser respondido.
5. Encerre a sessão. **Esperado:** o botão **Enviar prompt pronto** fica desabilitado ("A sessão está encerrada").
6. De volta às Configurações, **Restaurar padrão** do item volta os cinco padrões; o de cada prompt padrão editado volta só aquele (e precisa de **Salvar prompts**).

### 10.4 Painel de contexto (#426)

Rode no Windows (WSL) e no macOS com o Mac mini remoto.

1. Numa sessão viva de issue, clique **Contexto** no cabeçalho (ícone de painel à direita). **Esperado:** um painel de uns 320 px à direita do console, com **Work item** (status, branch, worktree e sessões anteriores), **PR**, **Decisões** e **Eventos**; o console encolhe e se reajusta (sem cortar linhas).
2. Feche o app e abra de novo. **Esperado:** o painel volta aberto (o estado fica na máquina). Ctrl+Alt+B (⌘⌥B no macOS), também com o foco no console, fecha e abre; Ctrl+B / ⌘B continua só com o painel lateral. Na paleta, **Sessão: Mostrar contexto** / **Ocultar contexto**.
3. **PR:** num item com PR, o número, o estado e o link abrem o PR. Num item com branch e sem PR, **Criar PR** abre a página de compare (no GitLab, a do MR novo).
4. **Decisões:** a mais nova primeiro, com **autônoma**/**orientada**, "pendente de revisão" ou "revisada no PR #n"; **Revisar decisões** abre a tela de revisão do item.
5. **Eventos:** cinco por vez; **Mostrar mais** traz os seguintes até acabar. Num ambiente anterior ao protocolo 2.9, a seção avisa "atualize o ambiente" e o resto do painel funciona.
6. **Recarga:** com o painel aberto, faça o agente pedir algo (needs_human) ou registre uma decisão. **Esperado:** em cerca de 1 s o painel mostra o status, a decisão e o evento novos, sem piscar a cada push.
7. **Status pelo hub:** com o ambiente enviando ao hub e a UI conectada a ele, **Mudar status ▾** no Work item é o mesmo seletor da tela Projeto (com o motivo); a mudança aparece no painel. Sem o hub, só o selo do status.
8. **Sessões anteriores:** uma sessão interrompida do item mostra **Recuperação ↗**, que abre a Recuperação; com o hub, as sessões de outros ambientes também aparecem.
9. **Split:** divida à direita com outra sessão. **Esperado:** o painel mostra a sessão da coluna em que você clicou no console; o **Contexto** da outra coluna passa o painel para ela (clicar de novo na mesma fecha).
10. **Janela estreita:** diminua a janela (ou abra o painel lateral largo) até o console ficar com menos de ~480 px (dois consoles abaixo de ~400 px cada no split). **Esperado:** o painel passa a ficar por cima do console, com sombra, e o PTY não muda de largura.
11. **Sessão do projeto (#0):** sem a seção PR; a pasta é o clone principal (com o aviso), e as decisões e eventos são os do #0. No gestor, só Decisões e Eventos.
12. Abra um shell no worktree (aba de shell) com o painel aberto. **Esperado:** o painel some na aba do shell e volta ao voltar para a sessão.
13. **Sessão (#110):** com o statusline instalado no ambiente, o topo do painel mostra **Sessão**: modelo e esforço, contexto (% e tokens na janela real), custo "(estimativa)" e duração, cache de prompt (acerto e validade) e **Plano da conta <e-mail>** com 5h e Semanal ("N% · renova HH:MM"). Janela que já passou do reset mostra "renovada … aguardando nova leitura", sem percentual. Na web, "Plano da conta" sem o nome. Sem o statusline, só modelo e contexto do transcript. Numa sessão parada ou encerrada, "Última leitura há …".

### 10.5 Muitas abas e sessão do projeto (#427)

Rode no Windows (WSL) e no macOS com o Mac mini remoto.

1. **Ordem por projeto:** abra sessões de dois projetos alternando (A, B, A). **Esperado:** a segunda de A entra logo depois da primeira de A, antes da de B. Passe o mouse numa aba: o tooltip mostra o título, o projeto e o ambiente.
2. **"Fechar encerradas" com dez abas:** abra dez abas (sessões e shells, de dois projetos). Encerre três sessões normalmente (`/exit`), mate uma quarta com `kill -9` (fica **interrompida · recuperável**) e saia de um shell com `exit`. Clique com o botão direito numa aba › **Fechar encerradas**. **Esperado:** saem as três encerradas e o shell encerrado; a interrompida recuperável fica. Até fechar, as abas encerradas mostram o título do item (não "Sessão"). O botão **Fechar encerradas** do cabeçalho da árvore faz o mesmo e fica desabilitado sem abas encerradas.
3. **Fechar outras / à direita:** no menu de uma aba do meio. **Esperado:** "outras" deixa só ela (ativa); "à direita" fecha as seguintes. As sessões do agente cujas abas fecharam seguem vivas na árvore (fechar a aba não encerra o agente).
4. **Shell ocupado:** deixe `sleep 60` rodando num shell e use **Fechar outras** a partir de outra aba. **Esperado:** uma confirmação única abaixo da faixa de abas ("1 shell tem um comando rodando. Fechar encerra os processos.") com **Fechar n abas** e **Cancelar**; confirmando, o shell encerra (some da árvore). Sem comando rodando, fecha direto.
5. **Fechar as do projeto:** no menu da aba (**Fechar as do projeto <nome>**) e no menu de contexto do grupo na árvore (botão direito ou Shift+F10: **Fechar as abas deste projeto**). **Esperado:** só as abas de sessão e de shell daquele projeto fecham.
6. **Lista de abas:** abra abas até a faixa rolar. **Esperado:** aparece o ⌄ no fim da faixa; ele abre a lista com o filtro em foco e o projeto de cada aba. Digite parte do título ou do projeto, use ↑/↓ e Enter: a aba ativa e aparece na faixa. Esc fecha e devolve o foco ao ⌄. Com a janela larga o bastante, o ⌄ some.
7. **Sessão do projeto (#0):** abra uma sessão do projeto. **Esperado:** a aba é "Sessão do projeto · <projeto>"; na árvore, a linha fica no topo do grupo, antes das issues. O menu ⋯ tem **Abrir repositório no GitHub** (sem Abrir PR nem Abrir item no projeto).
8. Conclua um work item com a aba aberta. **Esperado:** a aba não fecha sozinha.

## 11. Atualizações

Pré-requisito: uma versão nova no `update_ref` do ambiente (padrão `release`, a última release publicada). Para testar sem publicar uma release, use `update_ref = "develop"` no `~/.config/ctower/config.toml` da distro e rode `ctower restart`.

1. Em **Configurações → Atualizações**, clique **Verificar agora**. **Esperado:** cada ambiente mostra a versão e o commit instalados e "X · N commit(s) novo(s)". O detalhe **Commits novos** lista os commits.
2. Sem sessões vivas, clique **Atualizar** no ambiente e confirme. **Esperado:** a linha passa por "buscando o código…", "compilando…" e assim por diante. A primeira vez leva alguns minutos, porque é um build completo. Depois aparece "reconectando…" e, sem você fazer nada, "atualizado para X · <commit>". Na distro, `ctower status` mostra a versão nova.
3. Com uma sessão viva, clique **Atualizar**. **Esperado:** a confirmação avisa que "1 sessão(ões) viva(s) serão encerradas" e o botão vira **Atualizar e encerrar sessões**. Cancele. No terminal da distro, `ctower update` recusa e diz quantas sessões há.
4. Falha: na distro, troque `update_ref` para um ref que não compila (ou que não existe) e atualize. **Esperado:** a linha mostra "falhou: …" com o **Fim do log**, e o daemon segue na versão anterior, conectado.
5. Rollback: em **Configurações → Ambiente**, **Reverter** e confirme. **Esperado:** volta à versão anterior e a UI reconecta. Com sessão viva, a confirmação avisa e o botão vira **Reverter e encerrar sessões**.
5a. Em **Configurações → Ambiente**, troque o **Canal** (`update_ref`) para `develop` e o **Intervalo de sincronização** para 60. **Esperado:** aplica sem restart (o `config.toml` da distro mostra os valores). Intervalo 10 é recusado na hora. Com `develop`, o item avisa "Seguindo a branch develop: cada merge vira atualização"; **Trocar para release** (ou **Restaurar padrão**) volta a `release` e o aviso some.
6. App: com uma release mais nova que a instalada, abra o app. **Esperado:** "App X disponível" no cabeçalho. Em **Atualizações → Atualizar o app → Atualizar e reiniciar**, o download mostra a porcentagem, o instalador roda sem perguntas e o app reabre na versão nova.
7. Incompatível: com um daemon de protocolo major diferente, **Esperado:** o aviso no topo oferece **Atualizar <ambiente>** (daemon defasado) ou **Atualizar o app** (app defasado).

## 12. Gestor de projetos

Pré-requisito: um ambiente ligado ao hub e com o token de agente gravado (`cthubd agent-token <nome>` no hub e `ctower hub set-agent-token` no ambiente; `provision.sh --hub --env` já faz os dois). O hub precisa ter pelo menos um projeto com issues no espelho do GitHub.

1. Na tela **Hub**, clique **Gestor de projetos**. **Esperado:** o diálogo lista só os ambientes com token de agente. Sem nenhum, ele explica como gravar o token e **▶ Iniciar gestor** fica desabilitado.
2. Escolha **Um projeto** e o projeto. **Esperado:** o prompt muda para "Foco: owner/repo…" e cita o ambiente. Edite o prompt e troque o escopo de novo: o seu texto não é sobrescrito.
3. **▶ Iniciar gestor**. **Esperado:** abre a aba do terminal com o rótulo **Gestor de projetos**. A barra da sessão mostra a pasta (`~/.local/share/ctower/gestor`) e o botão **Revisar decisões do gestor**, sem **Abrir PR**. Na **Sala de controle**, o tile diz "Gestor de projetos · hub inteiro". De volta à tela Hub, o botão virou **Abrir gestor · <ambiente>**.
4. Peça ao gestor "proponha P0 para a issue N de owner/repo". **Esperado:** ele usa `portfolio_propose`. Na tela Hub, **Propostas do gestor** mostra a proposta em até alguns segundos, com o badge de contagem, "prioridade: não triado → P0", a justificativa, o ambiente e a idade. Nada muda no projeto antes da aprovação.
5. **Aprovar**. **Esperado:** "Proposta #N aprovada." A proposta vai para **Decididas e obsoletas**. Na tela Projeto, o item ganha o selo `P0` na árvore e no Kanban e vai para o topo da coluna. No painel do item, a linha do tempo mostra `priority_set` e a seção de decisões traz a decisão orientada "Proposta #N aprovada…".
6. Peça duas propostas e, antes de decidir, mude à mão a prioridade de um dos alvos (painel do item → **Prioridade**). **Esperado:** essa proposta some das pendentes e aparece como obsoleta, com "valor atual mudou…". Marque a outra, escreva uma nota e clique **Rejeitar marcadas (1)**. **Esperado:** a contagem volta a 0 e nada é aplicado.
7. Peça ao gestor para fechar uma issue ou comentar num PR. **Esperado:** o comando é bloqueado ("o gestor não faz `gh issue close`…"). Peça para criar uma issue. **Esperado:** o Claude Code pede a sua confirmação no terminal antes de rodar `gh issue create`.
8. **Saúde e riscos** na tela Hub: com um item bloqueado há mais de 2 dias, ou um PR aberto parado há mais de 3, **Esperado:** o sinal aparece com a gravidade e o limiar, e o link leva ao projeto. **mostrar informativos** traz os informativos (ex.: issues não triadas). As linhas do índice de **Projetos** mostram a contagem de críticos e avisos.
9. No índice de **Projetos**, arraste um projeto ou use **Alt+↑**/**Alt+↓** na linha para trocar a ordem de dois projetos (passo 3.7). **Esperado:** a lista muda de ordem. No ranking, a classe vem primeiro: um P1 do projeto de cima vem depois de qualquer P0 do de baixo.
10. No painel de um item com prioridade, **Prioridade → Subir na ordem de P1**. **Esperado:** o item troca de lugar com o vizinho da mesma classe no Kanban. Na árvore, **Ordenar → prioridade** mostra a mesma ordem.
11. Feche o app com o gestor vivo e reabra. **Esperado:** a sessão segue; se o ambiente cair, a recuperação retoma o gestor na mesma pasta, com os mesmos limites.
12. Em **Configurações → Templates**, edite **Gestor de projetos**, salve e abra o diálogo do gestor de novo. **Esperado:** o prompt vem do template editado, com `{{scope}}` e `{{env}}` trocados.
13. Com o gestor tendo registrado ao menos duas decisões autônomas, clique **Revisar decisões do gestor**. **Esperado:** a tela diz "O gestor não abre PR…", não tem **Abrir PR** nem **Comentar no PR**, e **Marcar as N como revisadas** está habilitado.
14. Em uma decisão, clique **Revisada**. **Esperado:** só essa sai da lista e o contador da barra diminui em 1.
15. Clique **Marcar … como revisadas** para o resto. **Esperado:** a lista fica vazia ("Nenhuma decisão pendente"). Com o hub conectado, a revisão chega a ele sem número de PR.
16. Abra a revisão de uma issue comum sem PR no espelho. **Esperado:** **Marcar** continua desabilitado.

## 13. Docs dos projetos (épico #445)

Pré-requisito: hub 1.9 ou maior com `docs_dir` configurado (o `cthubd` cria o marcador `.ct-docs-root`), um ambiente WSL 2.8 ou maior com `docs_root` apontado para o compartilhamento montado (veja "Docs dos projetos" em `docs/hub.md`) e um projeto atribuído a ele, com pelo menos um épico no espelho.

1. Na tela **Projeto** (ou **⚙** na linha do projeto no índice de **Projetos**), abra **Configurações › Docs** e clique **Editar docs** (ou **Configurações › Geral → Editar**, que edita tudo junto). **Esperado:** o grupo **Docs do projeto (fora do repositório)** mostra **Pasta de docs do projeto** desmarcada e as listas de pastas desabilitadas. Marque, escreva `analises` e `specs/telas` (uma por linha) em **Pastas do projeto** e `prompts` em **Pastas de cada épico**, e salve. **Esperado:** o detalhe mostra "Docs: ligados · _projeto: analises, specs/telas · épico: prompts" e o caminho `<docs_dir>/<owner>__<repo>`. Editar só o nome não mexe nos docs.
2. Com um hub anterior (1.6 ou menor), abra **Editar**. **Esperado:** no lugar dos campos, o aviso "Este hub não tem docs dos projetos…", e salvar funciona sem mandar `docs`.
3. Na tela **Projeto**, clique **Abrir pasta de docs** no cabeçalho. **Esperado:** o Explorador do Windows abre em `\\wsl.localhost\<distro>\<docs_root>\<owner>__<repo>`, com `_projeto\analises` e `_projeto\specs\telas` criadas.
4. Na árvore, clique com o botão direito num épico e escolha **Abrir pasta de docs do épico**. **Esperado:** abre `epicos\<n>-<slug>` com o `README.md` e `prompts`. Renomeie a pasta para `<n>-outro-nome` e repita: abre a pasta renomeada (não cria outra). Numa sub-issue, o menu não tem a ação.
4a. No Mac, com o `ctowerd` local (LaunchAgent, `docs/ambiente-macos.md`, registrado no app como remoto em `ws://127.0.0.1:7878/ws`) e `docs_root = "/Volumes/ctdocs"`, clique **Abrir pasta de docs**. **Esperado:** o Finder abre `/Volumes/ctdocs/<owner>__<repo>`, e o do épico abre `epicos/<n>-<slug>`. Um ambiente remoto apontado para outro host (ex.: `ws://mac-mini:7878/ws`) deixa o botão desabilitado.
5. Desligue os docs do projeto no hub e espere o pull do ambiente. **Esperado:** **Abrir pasta de docs** fica desabilitado, e passar o mouse mostra "Docs desligados neste projeto…". Com um ambiente remoto de verdade só (URL de outra máquina), a dica diz que só ambientes desta máquina abrem a pasta; sem `docs_root` no ambiente, "docs_root não configurado…".
6. Derrube a montagem (ou renomeie o `.ct-docs-root`). **Esperado:** em até um ciclo do `env.info`, o botão fica desabilitado com "docs_root … inacessível…", o ambiente ganha o selo **docs inacessíveis** nos detalhes do botão de saúde da Sala de controle, e o aviso "<ambiente>: pasta de docs inacessível" aparece na faixa **Precisa de você** e na aba **Avisos** do painel inferior. **Ver documentação** abre a seção "Docs dos projetos" do `docs/hub.md` no navegador. Restaure a montagem: o aviso some.
7. Em **Manutenção → Backup e snapshots**, veja o bloco **Docs dos projetos**. **Esperado:** a pasta dos docs, o último pacote (há quanto tempo, nome e tamanho), o último envio remoto, a agenda, a retenção e o limite.
8. Clique **Fazer backup agora** no bloco dos docs. **Esperado:** "Backup dos docs feito." e o último pacote atualizado; o **Fazer backup agora** do topo roda só o hub.db. Troque **Pacotes dos docs mantidos** para 10 e salve. **Esperado:** "Configuração do backup dos docs salva." e a retenção mostra 10. Limite 5000 MB não deixa salvar.
9. Com `docs_backup_max_mb` abaixo do tamanho dos docs, rode o backup dos docs. **Esperado:** "Backup dos docs não rodou…", a linha **Última rodada** com o tamanho, e o aviso "Docs acima do limite do backup" no bloco e na faixa **Precisa de você** (com **Configurar backup** levando ao bloco).
10. Na PWA (celular), abra **Hub → Visão geral**. **Esperado:** o cartão **Backup dos docs** com o mesmo estado, só leitura, sem botões; **Abrir pasta de docs** não aparece na tela Projeto.

## 14. Ver issue (#434)

Pré-requisito: hub 1.10 ou maior; para projeto Jira, o ambiente de sync 2.9 ou maior e online.

1. Na tela **Projeto**, abra uma issue do GitHub com descrição (títulos, checklist, código, tabela, imagem). Clique **Ver issue**, ao lado de **Abrir issue no GitHub ↗**. **Esperado:** a modal com o número, o título e a descrição renderizada; checklist só de leitura; segue o tema claro/escuro.
2. Na descrição, clique numa referência `#n` do mesmo repositório. **Esperado:** a modal fecha e a aba daquela issue abre no app. Clique num link externo: abre no navegador.
3. Feche com **Esc**, de novo com **✕** e com clique fora. Edite a descrição no GitHub e abra de novo. **Esperado:** a versão nova (nada fica guardado entre aberturas).
4. Numa issue sem descrição. **Esperado:** "Sem descrição.".
5. Num projeto Jira + GitLab, **Ver issue** numa issue com wiki markup (títulos `h2.`, `*negrito*`, `{code}`, tabela `||`). **Esperado:** convertido para Markdown; chaves `PROJ-n` do projeto abrem a aba do item. Pare o `ctowerd` do ambiente de sync e tente de novo: **Esperado:** "ambiente offline…" e o botão **Abrir no Jira ↗**.
6. Com um hub 1.9, passe o mouse em **Ver issue**. **Esperado:** desabilitado com "Atualize o hub…". Com o hub fora do ar (tela local), desabilitado com "…fora do ar".
7. Na PWA, repita o passo 1. **Esperado:** o mesmo comportamento.

## 15. Celular/PWA e descoberta de funções (épico #24)

1. Atalhos (#27). No desktop, fora de campos de texto, aperte **?**. **Esperado:** a folha **Atalhos e gestos**, agrupada por tela (Geral, Paleta de comandos, Abas e painel lateral, Terminal, Árvore de sessões, Projetos, Iniciar sessão), com ⌘/⌥ no macOS. **?** de novo, **Esc**, **✕** ou clique fora fecham, e o foco volta para onde estava. Digite **?** num campo de busca e no console. **Esperado:** vira texto, sem abrir a folha. A folha também abre por `>atalhos` na paleta e pelo botão **?** da barra de status.
2. No índice de **Projetos**, passe o mouse no nome de um projeto. **Esperado:** "Abrir · arraste ou Alt+↑/↓ para mudar a prioridade" (só quando reordenar é permitido).
3. Web (#26). Na PWA, num navegador de desktop. **Esperado:** **+ Novo projeto** no índice e o **+** de **Projetos** na lateral da Sala de controle aparecem desabilitados com "Cadastro e edição no app desktop"; em **Configurações** do projeto, **Atribuir a ambiente**, **Trocar ambiente de sync** e **Editar docs** também; em **Regras do agente**, **Editar**, **Importar CLAUDE.md** e **Aprovar/Rejeitar proposta**; em **Hub › Quarentena**, **Cadastrar projeto** e **Descartar**. No Hub, o grupo **Segurança** aparece com "Só no app desktop" e abre a página explicativa. Nenhuma dessas ações some sem aviso; Terminal e Manutenção continuam fora da web, salvo a tela **Logs** (seção 17).
4. Celular (#25). Na PWA com a janela em 360 px (ou num celular), abra **Projetos**. **Esperado:** o índice no corpo, com a gaveta fechada. Abra um projeto. **Esperado:** a trilha **Projetos › <projeto>** no topo, as abas como controle segmentado e, em **Itens**, **Árvore | Quadro**, o filtro e a árvore no corpo, sem abrir a gaveta. Toque num item: ele abre, e a árvore passa a ficar na gaveta (☰). Nenhum texto fala em Ctrl+K, atalho ou painel lateral. Toque **Projetos** na trilha: volta ao índice.
5. Ainda no celular, abra a folha de atalhos pela paleta (lupa → `>atalhos`). **Esperado:** só gestos de toque (☰, título da aba, lupa, sino, tela atual na barra inferior, ⋯), sem teclas.

## 16. Termos e lugares (épico #20)

Pré-requisito: o hub e dois ambientes ligados a ele (seção 9), com um projeto atribuído e uma limpeza pendente (um work item concluído com worktree).

1. Nomes das ações (#21). Passe o mouse no botão da barra de título. **Esperado:** **Buscar issues agora**, com a dica de que busca as issues no rastreador em todos os ambientes conectados. Na Sala de controle, cada ambiente tem **Enviar ao hub** abaixo da linha, com a dica de que envia agora as mudanças pendentes (sessões, work items e eventos). Clique. **Esperado:** "Enviando…" e depois a hora do último envio. Na paleta, digite `sincronizar`. **Esperado:** acha **Buscar issues agora**. Abra o painel inferior **Sincronização**. **Esperado:** as linhas "busca de issues · GitHub · <projeto>" e "envio ao hub", com os mesmos termos dos botões.
2. Limpeza num lugar só (#22). Em **Configurações**, procure "limpeza". **Esperado:** não existe mais a seção **Ambiente › Limpeza**; o único resultado é o atalho em **Projetos locais**, **Abrir em Manutenção › Limpeza ›**, que abre **Manutenção › Limpeza** com as **Regras** (de `[cleanup]`, valem para o ambiente inteiro), o plano e **Limpar**.
3. Em **Manutenção › Limpeza**, escolha um projeto em **Projeto da limpeza**. **Esperado:** o plano, o **Limpar tudo** e o que ficou fora do hub mostram só esse projeto, e a trilha mostra o projeto; trocar de ambiente mantém o filtro. **Limpar tudo** limpa só os itens desse projeto.
4. No projeto, abra **Configurações › Limpeza** e clique **Abrir a limpeza do projeto ›**. **Esperado:** **Manutenção › Limpeza** já filtrada no projeto, num ambiente que o tem (de preferência um conectado). Na paleta, `>limpeza <repo>` abre a mesma seção do projeto. Na PWA, a seção **Limpeza** aparece desabilitada, com "Secrets, limpeza e exclusão do projeto no app desktop".
5. Detalhe do ambiente (#23). Na Sala de controle, clique na linha de um ambiente. **Esperado:** abre a aba "<ambiente>" com o índice **Conexão · Recursos · Hub · Projetos atribuídos · Atualização · Configuração do daemon · Limpeza**; cada seção troca o título da aba ("<ambiente> · Atualização"). **Hub** mostra a ligação, o token do gestor, **Enviar ao hub** e, sem ligação, os comandos da CLI (`cthubd add-env`, `ctower hub set-token`) já com o nome do ambiente. **Limpeza** mostra o resumo e **Abrir a limpeza de <ambiente> ›**.
6. Os outros lugares viram atalhos: **Configurações → Ambientes** (botão **Detalhes**), o escopo **Ambiente** das Configurações (**Tudo sobre <ambiente> ›**), **Hub › Ambientes** (o nome abre a seção **Hub**) e **Manutenção › Atualizações** (o nome abre a seção **Atualização**). Na paleta, `ambientes` abre o índice dos ambientes e `ambiente <nome>` abre o detalhe. Na PWA, `/?go=env&env=<id>&section=hub` abre o detalhe na seção **Hub**; `section=update` cai em **Conexão**, e **Atualização**, **Configuração do daemon** e **Limpeza** aparecem no índice desabilitadas com "Atualização, configuração do daemon e limpeza no app desktop" (#26).

## 17. Logs (#65)

Pré-requisito: o hub e um ambiente ligados (seção 9), os dois já na versão com a tela Logs.

1. Em **Manutenção**, abra **Logs**. **Esperado:** a fonte **Hub**, as últimas linhas do `cthubd`, o caminho do arquivo (`~/.local/state/ctower/logs/cthubd.jsonl`, ou `~/Library/Logs/ctower/` no macOS) e o botão **Seguir** ligado. Rode `ctower status` ou abra outra tela que chame o hub. **Esperado:** as linhas novas aparecem sozinhas, sem recarregar.
2. Troque o nível para **Avisos e erros** e digite um texto na busca. **Esperado:** só as linhas com esse nível ou mais grave e com o texto. **Carregar anteriores** traz as mais antigas que passam no mesmo filtro.
3. Clique **Pausar** e espere chegar linha nova. **Esperado:** o botão vira "Pausado (N novas)" e a lista fica parada. Clique de novo: as novas entram. **Quebrar linhas** alterna entre quebrar as linhas longas e a rolagem horizontal.
4. Selecione um trecho e clique **Copiar**. **Esperado:** cole num editor e veja só o trecho. Sem seleção, o botão copia as linhas da tela. Clique **Exportar .jsonl**. **Esperado:** "Exportado para …/Downloads/ctower-logs-hub-<data>.jsonl", com uma linha JSON por evento.
5. No detalhe do ambiente (Sala de controle → linha do ambiente), clique **Logs do ambiente**. **Esperado:** a fonte **Ambiente: <nome>**, com as linhas do `ctowerd`. Pare o daemon (`systemctl --user stop ctowerd`). **Esperado:** "Ambiente offline: <nome> está sem conexão agora…", em vez de um erro genérico. Suba de novo: o log volta e segue ao vivo.
6. Na Visão geral do **Hub**, clique **Logs do hub**: abre a mesma aba na fonte **Hub**. Na paleta, `Logs: esta UI` abre a fonte **Esta UI**. **Esperado:** "app aberto" e os erros da UI desde a abertura. Feche e reabra o app: as linhas da execução anterior aparecem acima de "Esta execução (app aberto às …)".
7. Segredos: rode no ambiente uma ação que registre uma URL com `?token=` ou um `Bearer` (por exemplo, `RUST_LOG=debug` no serviço) e procure na tela e no arquivo exportado. **Esperado:** `token=***` e `Bearer ***`, nunca o valor.
8. Web (PWA). **Esperado:** **Logs** aparece na paleta (sem o resto da Manutenção). O hub segue ao vivo. No ambiente, **Seguir** aparece desabilitado com "Seguir o log de um ambiente fica no app desktop; use Atualizar", e **Atualizar** traz as linhas novas. **Esta UI** mostra só esta aba, desde que abriu. **Exportar** baixa o arquivo pelo navegador.

## 18. Sincronizar um projeto e o erro de sync por projeto (#90)

Pré-requisito: um ambiente conectado com um projeto do GitHub (com ou sem o hub), os dois já na versão com a #90.

1. Abra o projeto (aba **Itens**). **Esperado:** no cabeçalho, "Último sync: há X min" e o botão **Sincronizar este projeto**. Clique. **Esperado:** "Buscando issues…" e depois, ao lado, "Sincronizado por <ambiente>: N issues, M PRs…", o mesmo texto do cartão **Buscar issues** da **Visão geral**. Só este projeto é buscado. Em **Visão geral**, o resultado aparece só no cartão.
2. No índice de **Projetos**, **⋯** (ou botão direito) na linha do projeto → **Sincronizar este projeto**. **Esperado:** "Buscando issues…" na linha e depois o resultado logo abaixo dela. O mesmo item existe no menu do projeto na lateral da Sala de controle, com o resultado sob a lista de projetos. Num projeto Jira sem o ambiente de sync conectado, o item aparece desabilitado com o motivo.
3. Na paleta, com a aba de um projeto ativa, digite `sincronizar`. **Esperado:** **Sincronizar este projeto** (roda no projeto da aba, com o resultado no cabeçalho) e **Sincronizar projeto…**, que troca a busca para "Sincronizar projeto: " e lista os projetos; o escolhido abre a **Visão geral** dele e roda lá.
4. Falha repetida: faça o sync do projeto falhar (por exemplo, um token sem acesso ao repositório) e espere 3 ciclos (ou use **Sincronizar este projeto** 3 vezes). **Esperado:** no cartão **Buscar issues** e no cabeçalho, "Sync falhando desde HH:MM (N rodadas)" com o erro, e o botão **Tentar de novo**; no índice de **Projetos**, o selo **sync falhando** (o erro na dica); na faixa **Precisa de você** e na aba **Avisos**, "<projeto>: sync falhando há N ciclos" com **Ver projeto**. Com 1 ou 2 falhas, só o cartão e o cabeçalho mostram.
5. Corrija a causa e sincronize. **Esperado:** na primeira rodada bem-sucedida o aviso, o selo e o "falhando" somem, e volta o "Último sync".
6. Web (PWA). **Esperado:** **Sincronizar este projeto** no cabeçalho, no menu da lista de **Projetos** e na paleta aparecem desabilitados, com "Buscar issues fica no app desktop" (ou "Fica no app desktop" no menu e na paleta); o estado do sync e os avisos aparecem igual.
7. Compatibilidade: com um ambiente ainda na versão anterior, **Esperado:** só "Último sync", sem "falhando", selo nem aviso de ciclos (o "Sync atrasado" de antes continua).

## 19. Selo do plano da conta (#107)

Pré-requisito: um ambiente com o statusline instalado (`ctower statusline install`, docs/ambiente.md, "Uso do plano") e logado no Claude Code; uma sessão interativa que já respondeu ao menos uma vez.

1. Barra de status, com uma sessão ativa no Terminal (ou numa tela de um ambiente). **Esperado:** o selo da conta do ambiente, "5h 72% · libera às 14:30 · sem. 64% · atualizado há X min", com o ponto verde. A dica mostra a conta, as duas janelas com o reset e diz que o percentual é da conta toda, não do projeto. Sem ambiente ativo (Sala de controle, Hub), o selo aparece se houver só uma conta. Clicar no selo abre a Sala de controle.
2. Tom. **Esperado:** a partir de 80% numa janela, o selo fica em aviso (laranja); a partir de 95%, crítico (vermelho). Com limiares mudados (seção 21), valem os da conta.
3. Sala de controle, painel lateral (**Projetos e contas**), grupo **Plano das contas**. **Esperado:** cada conta uma vez (pelo e-mail ou organização), com "5h: N% · libera às HH:MM", "Semanal: N% · libera em DD/MM às HH:MM", "atualizado há X min" e os ambientes que a usam. Dois ambientes na mesma conta aparecem sob a mesma conta, com o mesmo selo.
4. Responda na sessão. **Esperado:** o selo e a lista se atualizam sozinhos, sem recarregar (com hub, em até uns 6 s, depois do envio do ambiente).
5. Espere passar o reset da janela de 5h sem usar a conta. **Esperado:** "5h renovada às HH:MM · sem leitura nova", sem o percentual antigo, até a próxima resposta.
6. Ambiente sem login no Claude Code. **Esperado:** em **Plano das contas**, "Conta desconhecida" com a explicação e o ambiente, sem selo; na barra, "Plano: conta desconhecida". Ambiente sem o statusline (ou desatualizado): "statusline não instalado: sem leitura do plano" e o botão **Instalar statusline** (só no desktop, com o ambiente conectado).
7. Nenhuma sessão gravou uso ainda. **Esperado:** "sem leitura do plano", sem número.
8. Web (PWA). **Esperado:** o mesmo selo e a mesma lista, com o que o hub tem; sem e-mail, cada conta aparece como "Conta de <ambientes>"; sem o botão de instalar.

## 20. Uso por sessão (#109)

Pré-requisito: o mesmo da seção 19, com algumas sessões vivas (de preferência em dois ambientes, um deles numa conta diferente ou sem login).

1. Sala de controle, chip **Uso por sessão** no topo. **Esperado:** o título "Uso por sessão" e um grupo por conta, com o selo da conta no cabeçalho ("5h N% · libera às HH:MM · sem. N%") e "Ambientes: …". Em cada linha: o estado ("aguardando você", "rodando" ou "parada no turno"), o projeto e o item, o **custo estimado** ("US$ 1,50 (estimativa)"; a dica da coluna diz que não é a cobrança), o **contexto** em % da janela real ("42% de 200k"), **Parada há** (desde o último evento; "rodando" para a que está em andamento) e o modelo com o esforço. Clicar na sessão abre o terminal dela. Com mais de um ambiente, a linha diz o ambiente.
2. **Ordenar por**: **Custo estimado** (padrão) põe a mais cara no topo de cada grupo; **Tempo parada**, a parada há mais tempo. Sessões sem número (sem leitura, ou rodando) ficam no fim.
3. Sessão de ambiente sem o statusline (ou que ainda não respondeu). **Esperado:** "sem leitura" no custo e no contexto, sem número.
4. Ambiente sem login no Claude Code. **Esperado:** as sessões dele no grupo **Conta desconhecida**, no fim, com a explicação e sem selo.
5. Responda numa sessão. **Esperado:** o custo e o contexto dela se atualizam sozinhos em até uns 2 s (sem reler as outras); as demais se atualizam a cada 30 s.
6. Web (PWA). **Esperado:** a mesma visão, com a leitura pelo canal do hub; a conta aparece como "Conta de <ambientes>".

## 21. Alerta do plano e confirmação ao iniciar sessão (#108)

Pré-requisito: o da seção 19. Para forçar os níveis sem gastar a conta, baixe os limiares (passo 1).

1. Configurações › Este app › **Plano da conta** › **Limiares padrão**. **Esperado:** aviso 80 e crítico 95 nas janelas de 5h e semanal. Ponha aviso 96 com crítico 95: "O aviso precisa ser menor que o crítico.", nada gravado; 0 ou 101: "Use números inteiros de 1 a 100.". Um valor válido grava ao sair do campo (ou Enter), e o selo muda de tom na hora.
2. **Limiares por conta**. **Esperado:** cada conta conhecida, "usa o padrão". Marcada, ganha limiares próprios (a partir do padrão), que valem para todos os ambientes dela; desmarcada, volta ao padrão. Conta configurada que sumiu aparece com **Remover**.
3. Baixe o aviso para abaixo do uso atual da janela de 5h e responda numa sessão. **Esperado:** uma notificação do sistema, "Plano da conta perto do limite", com a conta, o percentual e o horário de reset. Responda de novo, ou reabra o app: nenhuma notificação nova. Baixe o crítico também: uma notificação "Plano da conta quase esgotado".
4. Dois ambientes na mesma conta, sessões nos dois. **Esperado:** uma notificação por cruzamento, não uma por ambiente.
5. Configurações › Este app › Notificações › **Plano da conta**, desmarcado. **Esperado:** o selo muda de tom, sem notificação.
6. **Leitura velha demais** (padrão 60 min): ponha 1 e espere 2 min sem usar a conta. **Esperado:** o selo mostra o número sem o tom de aviso, nada notifica e a modal de início não pede confirmação. Janela já renovada também não alerta.
7. Iniciar sessão (▶ numa issue ou "Iniciar sessão de planejamento") com a conta no aviso. **Esperado:** "Uso do plano da conta" com o selo do ambiente e, antes do botão, "Conta …: janela de 5h em N%, libera às HH:MM. A janela está perto do limite."; **Iniciar sessão** inicia direto.
8. A mesma modal com a conta no crítico. **Esperado:** o aviso em vermelho, "iniciar pede confirmação"; **Iniciar sessão** (ou Ctrl/⌘+Enter) troca o rodapé por "Janela do plano quase esgotada. Iniciar mesmo assim?" com **Voltar** e **Iniciar mesmo assim**; só este último inicia. Trocar o ambiente desfaz o passo.
9. Projeto atribuído a ambientes de contas diferentes (visão do hub). **Esperado:** a lista "Uso do plano da conta por ambiente" mostra a conta e o uso de cada ambiente; clicar numa linha escolhe o ambiente, e o aviso passa a ser o da conta dele.
10. Reiniciar o gestor de projetos com a conta no crítico. **Esperado:** o mesmo aviso e a mesma confirmação.
11. Web (PWA). **Esperado:** os limiares em Configurações › Plano da conta (guardados no navegador); a notificação só com a permissão de notificação já dada.

## 22. Adicionar issue pelo ID (#150)

Pré-requisito: um projeto Jira com o ambiente de sync escolhido e conectado (hub 1.12 e ambiente 2.12 ou maiores) e uma issue do projeto que esteja fora do JQL do cadastro (por exemplo, `ACME-123`).

1. Abra o projeto Jira (aba **Itens**). **Esperado:** no cabeçalho, o botão **Adicionar issue**. Num projeto GitHub, o botão não aparece.
2. Clique **Adicionar issue**. **Esperado:** o diálogo "Adicionar issue pelo ID" com o campo da chave já focado e o aviso de que, sem work item, a issue sai do espelho na próxima reconciliação do sync. Digite `ACME 123` e **Adicionar**. **Esperado:** "Chave inválida…" no próprio diálogo, sem chamar o ambiente.
3. Digite `ACME-123` (ou `acme-123`, `123` ou o link `…/browse/ACME-123`) e **Adicionar**. **Esperado:** "Adicionando…", o diálogo fecha, a árvore recarrega com a issue (e o épico dela, se não estava) e a aba do item abre.
4. Repita com a mesma chave. **Esperado:** só abre a aba do item (a issue já estava no espelho).
5. Uma chave de outro projeto (`OUTRO-1`) ou que não existe (`ACME-999999`). **Esperado:** a mensagem do ambiente no diálogo ("… é de outro projeto…", "… não existe no Jira…"), que segue aberto para corrigir.
6. Pare o `ctowerd` do ambiente de sync (ou, nas Configurações do projeto, deixe sem ambiente de sync). **Esperado:** **Adicionar issue** desabilitado, com o motivo na dica (o mesmo do **Sincronizar este projeto**).
7. Na paleta, digite `adicionar issue`. **Esperado:** **Projeto: Adicionar issue pelo ID… — <projeto>** para cada projeto Jira; escolher abre a aba **Itens** do projeto com o diálogo aberto.
8. Com o hub fora (visão local), no ambiente do projeto. **Esperado:** o mesmo botão e o mesmo diálogo, chamando o próprio ambiente. Na web (PWA), igual à visão do hub.
9. Sem iniciar sessão na issue adicionada, espere a próxima reconciliação com poda do sync. **Esperado:** a issue some da árvore (com work item, ela fica).

## 23. Templates de sessão por projeto (#166)

Pré-requisito: hub 1.13 e ambiente 2.13 ou maiores, com um projeto GitHub e um projeto Jira atribuídos ao ambiente.

1. Abra o projeto GitHub › **Configurações › Templates de sessão**. **Esperado:** três linhas (Issue e sub-issue, Épico, Sessão do projeto), todas "herdando o template global", cada uma com **Personalizar**.
2. Inicie uma sessão de issue antes de mudar nada. **Esperado:** o prompt é o mesmo de antes, e o rótulo mostra "template global". Repita no projeto Jira (template `jira_issue`).
3. **Personalizar** em Issue e sub-issue. **Esperado:** o editor abre com o template global de issue do rastreador (no projeto Jira, o `jira_issue`). Troque o texto (por exemplo, `Issue {{key}}: {{title}} em {{branch}}`) e **Salvar template**. **Esperado:** a linha passa a "template do projeto", com **Editar** e **Voltar ao global**.
4. Inicie uma sessão de issue. **Esperado:** o prompt vem do override, com as variáveis trocadas, e o rótulo diz "template do projeto". **Editar template ›** abre Configurações do projeto › Templates de sessão. Num épico e na sessão do projeto, o prompt e o rótulo continuam no global, e **Editar template ›** abre a aba do template global.
5. Num segundo ambiente atribuído ao mesmo projeto, depois do próximo pull. **Esperado:** a mesma sessão de issue usa o override.
6. **Voltar ao global** na linha de issue. **Esperado:** a linha volta a "herdando o template global" e a sessão de issue volta ao prompt de antes.
7. Com um hub anterior à 1.13. **Esperado:** a seção mostra só o aviso para atualizar o hub, sem ações. Na web (PWA), as linhas aparecem sem as ações de mudar.

## 24. Visualizador de markdown (#167)

Pré-requisito: um ambiente 2.14 ou maior com uma sessão de issue rodando num projeto com docs ligados e `docs_root` acessível. Para o caso entre máquinas, a UI numa máquina (por exemplo, o app no macOS) e o ambiente em outra (Linux), registrado como remoto.

1. Na sessão, peça ao agente: "crie `docs/plano.md` com um título, uma lista e um diagrama ` ```mermaid graph TD; A-->B ``` ` e compartilhe com `share_file`". **Esperado:** no painel de contexto da sessão (**Contexto**), a seção **Arquivos** mostra o arquivo (com o título dado, se houver) assim que o agente chama a ferramenta, sem recarregar.
2. Clique no arquivo. **Esperado:** abre uma aba com o nome do arquivo, o caminho completo no ambiente e o nome do ambiente no cabeçalho; o markdown formatado e o diagrama desenhado. Troque o tema da UI (claro/escuro): o diagrama é redesenhado, legível nos dois.
3. Clique **Raw**. **Esperado:** o texto-fonte em fonte monoespaçada. Feche e reabra a aba: continua em Raw (lembrado nesta máquina). Volte para **Formatado**.
4. Peça ao agente para acrescentar um bloco ` ```mermaid ` inválido no fim e clique **Recarregar**. **Esperado:** o bloco inválido mostra "Diagrama Mermaid inválido: …" e o código; o resto do documento (inclusive o primeiro diagrama) continua normal.
5. Peça ao agente para chamar `share_file` com `/etc/hosts`, com um `.md` fora da worktree (por exemplo, no clone principal) e com `../x.md`. **Esperado:** as três chamadas voltam com erro da ferramenta, e nada novo aparece em **Arquivos**.
6. No console da sessão, com o caminho de um `.md` da worktree impresso (por exemplo, `ls docs/*.md` num shell ou a saída do agente), passe o mouse e dê Ctrl+clique (Cmd+clique no macOS). **Esperado:** o caminho fica sublinhado e abre no visualizador. Um caminho `.md` fora da worktree e da pasta de docs não vira link.
7. Na tela **Projeto**, clique **Arquivos de docs**. **Esperado:** o diálogo lista os `.md` da pasta de docs do projeto (com tamanho e data), com filtro por nome; um clique abre no visualizador. No menu de contexto de um épico, **Arquivos .md do épico** lista só a pasta do épico. Com docs desligados, ambiente anterior à 2.14 ou `docs_root` inacessível, o botão fica desabilitado com o motivo na dica.
8. Na PWA (celular), abra a sessão pela Sala de controle. **Esperado:** a seção **Arquivos** no painel da sessão; tocar num arquivo abre o mesmo visualizador, com Formatado/Raw e o diagrama. **Arquivos de docs** também funciona na tela Projeto.

## 25. Visualizador de diff (#168)

Pré-requisito: um ambiente 2.15 ou maior com uma sessão de issue rodando, com pelo menos dois commits na branch. Para o caso entre máquinas, a UI numa máquina e o ambiente em outra, registrado como remoto.

1. Peça ao agente para alterar um arquivo já commitado, criar um arquivo novo (sem `git add`), apagar um arquivo, renomear outro com `git mv` e adicionar uma imagem `.png`. Clique no ícone **Ver diff** do cabeçalho da sessão. **Esperado:** abre a aba "Diff · #n" no modo **Branch**, com a base (`origin/<base>` e o merge-base) no cabeçalho; a lista mostra cada arquivo com a letra do status (A, M, D, R), os +/− e o novo marcado "não rastreado"; a renomeação aparece como "antigo → novo"; a imagem mostra "Arquivo binário". Confira no terminal: `git diff $(git merge-base origin/<base> HEAD) --stat` mais o arquivo novo.
2. Clique num arquivo `.rs` ou `.ts`. **Esperado:** o diff unificado com números das linhas e realce de sintaxe, legível nos temas claro e escuro. Clique **Lado a lado**: a versão antiga à esquerda e a nova à direita. Feche e reabra a aba: continua lado a lado.
3. Clique **Não commitado**. **Esperado:** só o que ainda não foi commitado (o mesmo que `git diff HEAD`, mais os arquivos novos).
4. Clique **Commit** e escolha no seletor um commit da branch (hash curto, mensagem, autor e quando). **Esperado:** o diff igual ao `git show <commit>`. Peça ao agente para commitar algo e clique **Recarregar**: o commit novo aparece no topo da lista.
5. Peça ao agente para gerar um arquivo com mais de 3000 linhas. **Esperado:** aparece "Diff grande" com o total de linhas; **Mostrar mesmo assim** abre o patch (ou, acima de 1 MiB, "grande demais para mostrar").
6. Na tela **Projeto**, abra o item: **Ver diff** no painel do work item (um por ambiente, se houver mais de um). Na **Revisão**, um item com PR aberto mostra **Ver diff** ao lado de "Abrir PR". Com o ambiente desconectado ou anterior à 2.15, o botão fica desabilitado com o motivo na dica.
7. Na PWA (celular), abra a sessão pela Sala de controle e toque **Ver diff**. **Esperado:** a mesma tela, com a lista de arquivos acima do diff.

## 26. Sessão de release (#204)

Pré-requisito: hub 1.24 e um ambiente 2.23 com um projeto GitHub de teste (por exemplo `acme/acme-web`, com o fluxo do release-please) atribuído. Não use um repositório de produção.

1. Em **Configurações do projeto › Release**, clique **Editar release**, ligue a sessão de release e salve. **Esperado:** "ligada", o fluxo `develop → main` e o secret `CT_RELEASE_GH_TOKEN`: ausente. Troque o destino para `develop`: o formulário avisa que origem e destino precisam ser diferentes e não salva.
2. Na tela do projeto, clique **Criar release**. **Esperado:** a modal "Sessão de release" com o estado (diferença de conteúdo, PRs abertos, última release) e o início bloqueado com "Cadastre o secret CT_RELEASE_GH_TOKEN...".
3. Cadastre o token exclusivo em **Secrets e variáveis** do projeto e abra **Criar release** de novo. **Esperado:** o secret "cadastrado" (sem valor), o prompt do template de release e **Iniciar sessão** habilitado.
4. Inicie. **Esperado:** a sessão roda no clone principal; na sessão, `echo $CTOWER_SESSION_KIND` mostra `release`, e `gh pr merge 1` e `git push origin main` são bloqueados pelo guarda-corpo. `ctower release status` imprime o estado em JSON.
5. Abra **Criar release** com a sessão viva. **Esperado:** o início bloqueado com "já há uma sessão de release viva neste projeto".
6. Inicie uma sessão de issue do mesmo projeto e rode `ctower secret get CT_RELEASE_GH_TOKEN`. **Esperado:** "não existe para o projeto da sessão" (saída 2); `ctower release status` responde que só roda na sessão de release.
7. Num projeto Jira + GitLab, abra as Configurações. **Esperado:** sem a seção Release e sem o botão.

## 27. Moldura da Sala de controle (#357)

Pré-requisito: um ambiente com uma sessão rodando e outra esperando você. Para os chips do hub, um hub com uma execução de épico ativa e um projeto no modo autônomo.

1. Abra a **Sala de controle**. **Esperado:** no topo, o título, a data ("Sexta, 27 de novembro") e o número de projetos; os chips **N pedem você**, **N rodando**, **N concluídas hoje** e **Uso por sessão** e, com hub, **N épicos em execução** e **Piloto ligado · N projetos** (ou **Piloto pausado**). À direita, o botão de saúde ("Hub e N ambientes conectados · N avisos"). Não há grade de terminais nem fim do dia na tela inicial.
2. **Esperado:** "Precisa de você" com uma linha por item: o tipo, o projeto, o item com o detalhe, há quanto tempo e o botão de ação (**Responder**, **Recuperar** com **Descartar**, **Ver projeto**, **Ver hub** etc.). O resumo diz "N itens · mais antigo há X".
3. Clique **Recolher**. **Esperado:** só o cabeçalho com o resumo e **Mostrar**. Feche e abra o app (ou recarregue a PWA). **Esperado:** continua recolhida.
4. Clique **N rodando**. **Esperado:** o título "Rodando", o link **‹ Sala de controle**, a grade só com as sessões que rodam, **Agrupar por projeto** e a densidade. Clique o chip de novo (ou o link). **Esperado:** volta à tela inicial. **N pedem você** mostra a lista aberta e os tiles de quem espera; **N concluídas hoje**, o fim do dia (em revisão e concluídas); **Uso por sessão**, a tabela por conta.
5. Clique **N épicos em execução** e **Piloto ligado · N projetos**. **Esperado:** abrem **Hub › Execução de épicos** e **Hub › Painel do piloto**.
6. Bloco do piloto automático (com hub com o agendador). Role a Sala de controle até o fim. **Esperado:** acima de **Infraestrutura**, o bloco **Piloto automático** com o estado (Ligado, Pausado, Aguardando faixa…), o último ciclo, **Pausar tudo**/**Retomar** e **Painel do piloto ›**; uma linha por conta (uso da semanal e "pode iniciar agora", ou o limite atingido e as sessões estacionadas); uma linha por projeto autônomo (ambiente online, "Agora: #N", "Próxima: #N" ou "Nada inicia agora: motivo", fila, `wip/autonoma` com conflito e CI, "Desde o resumo"); e o horário do resumo e o último evento. Clique **Pausar tudo**. **Esperado:** o estado vira Pausado e o botão vira **Retomar**; o chip do topo acompanha. Sem hub, ou com hub anterior ao agendador, o bloco não aparece. Na PWA, as contas aparecem como `conta-N`.
6. Clique o botão de saúde. **Esperado:** abaixo do topo, o hub (nome, revisão da configuração, avisos) e cada ambiente (conexão, configuração, envio ao hub com **Enviar ao hub**), mais os avisos de infraestrutura com a ação de cada um. A linha do ambiente abre o detalhe dele.
7. No rodapé **Infraestrutura**: "<hub> · snapshot há X", os ambientes conectados (os caídos à parte, em destaque), os avisos de backup e **Ver manutenção ›** (na PWA, **Ver hub ›**).
8. Derrube o hub. **Esperado:** os chips do hub somem, o botão diz "Hub indisponível · N ambientes conectados", a lista mostra **Hub indisponível** e o rodapé "<hub> · indisponível". Sem hub configurado, o botão e o rodapé falam só dos ambientes.
9. Na PWA com 360 px: os chips quebram em linhas, cada item da lista ocupa um bloco (tipo e projeto em cima, há quanto tempo à direita, o botão embaixo) e nada rola na horizontal.

## 28. Cards por projeto na Sala de controle (#358)

Pré-requisito: o da seção 27, com dois projetos ou mais. Para as partes do hub: um projeto GitHub com um PR aberto, uma release publicada e uma execução de épico ativa, e, se houver, um projeto GitLab.

1. Abra a **Sala de controle**. **Esperado:** abaixo de "Precisa de você", a seção **Projetos** com um card por projeto, primeiro os que mais pedem você e, empatados, na ordem dos projetos. Os filtros **Todos · N**, **Com pendência · N** e **Com sessão rodando · N** filtram os cards.
2. Num card, o cabeçalho: o nome (clique abre o projeto), o repositório (no Jira, "Jira <chave> · owner/repo"), o badge **N pedem você** (o mesmo número das linhas do projeto em "Precisa de você"), **Tudo andando** ou **Parado**, e **autônomo** quando o modo autônomo está ligado.
3. **Agora**: as sessões do projeto com a issue e o estado (**Aguardando**, **Falhou**, **Rodando**). Clicar numa viva abre o terminal; na que falhou, abre o projeto. Sem sessão: "Nenhuma sessão rodando" ou "Sem sessão há N dias".
4. **Fluxo**: a barra e os números de Backlog, Em andamento, Em revisão e Feitas 7 dias. **Decisões a revisar**: "Nenhuma" ou "N autônomas".
5. Com hub: **PRs abertos** ("Nenhum", "N · checks ok", "N · checks rodando" ou "N · <check> vermelho"; o mouse sobre o valor lista os PRs), **Release** com a tag e "N entregas na develop sem release" (o mouse lista as entregas) e **Épicos em execução** com a barra "D de T sub-issues" e "Em andamento: #N · próxima #M" ou o motivo de estar parado. Clicar no épico abre a execução no Hub. No projeto GitLab: **MRs abertos** e "—" na release.
6. A última linha: "GitHub · sincronizado há X" (ou "sync atrasado", em destaque) e **Abrir projeto ›**.
7. Derrube o hub (ou abra sem hub). **Esperado:** os cards continuam, com sessões, fluxo, decisões e sync, sem PRs, release e épicos (nem seções vazias).
8. Na PWA com 360 px: um card por linha, sem rolagem horizontal; as linhas de sessão e os botões com área de toque cheia.

## 29. Checks e threads na revisão do item (#131)

Pré-requisito: hub 1.30 com a integração do GitHub ligada e um projeto GitHub de teste (por exemplo `acme/acme-web`). Abra um PR de uma issue com um check do Actions que falhe e deixe duas threads de review sem resolver: uma de um colaborador e outra de uma conta que não é colaboradora. Rode **Sincronizar agora**.

1. Na tela **Projeto**, abra a issue. **Esperado:** a seção "Checks e review" com o PR, "N checks, 1 falhou", o check falho em primeiro com "Ver log" e as threads agrupadas por arquivo; a do colaborador marcada, a outra desmarcada e com a marca "externo".
2. Clique **Ver log**. **Esperado:** as últimas linhas do log do job, lidas agora ("não ficam gravadas"). **Ocultar log** esconde; **Ver log** de novo mostra o mesmo sem nova leitura; **Ler de novo** relê. Confira que nada do log aparece no `hub.db` (`sqlite3 hub.db .dump | grep <trecho>` vazio).
3. Faça um push novo no PR antes do sync. **Esperado:** os checks aparecem com "de um commit anterior" até o próximo ciclo.
4. Na **Visão geral** do projeto, no cartão **Revisões**, abra "Checks e review do PR" na linha da issue. **Esperado:** o mesmo conteúdo; a leitura só acontece ao abrir. Desmarque uma thread aqui e volte à aba da issue: a seleção é a mesma.
5. Na PWA (celular), abra a issue e o cartão. **Esperado:** checks, threads e "Ver log" funcionam pelo hub. Com o hub anterior ao 1.30, a seção some da issue e o cartão pede para atualizar o hub.
6. Um commit status externo que falhou (sem job do Actions) mostra só "Ver no GitHub ↗", que abre a página do check.

## 30. Enviar ao agente (#132)

Pré-requisito: o da seção 29, com o ambiente 2.30 ou maior e uma sessão do item viva nele.

1. Na aba do item, em "Checks e review", veja a linha "Vai: 1 check falho e 1 thread." abaixo das threads. Marque a thread externa. **Esperado:** a linha passa a "2 threads (1 externa)".
2. Clique **Enviar ao agente…**. **Esperado:** "Montando o pedido…" e depois o texto: a instrução "Corrija e responda nas threads.", o aviso dos dados, o check falho com o fim do log e as threads marcadas, cada log e comentário entre `<<<DADOS>>>` e `<<<FIM DOS DADOS>>>`; o destino "Sessão viva em …" marcado e o tamanho em KB.
3. Edite o texto e clique **Enviar**. **Esperado:** "Pedido enviado à sessão viva em …" com **Abrir o terminal**; no terminal, o pedido colado de uma vez e enviado. Na linha do tempo do item (após o sync), o evento `pr_feedback_sent` com "via: input" e o resumo, sem o log (`sqlite3 ledger.db "select payload from event where type='pr_feedback_sent'"` sem trecho do log nem dos comentários).
4. Encerre a sessão e envie de novo. **Esperado:** "O item não tem sessão viva." e "Retomar a última sessão…" marcado; **Enviar** retoma a sessão com o pedido como prompt e abre o terminal; evento com "via: resume".
5. Escolha **Iniciar uma nova sessão** e **Continuar na modal**. **Esperado:** a modal de início com o pedido no fim do prompt; ao iniciar, evento com "via: start". Cancelar a modal não envia nada.
6. Com um ambiente anterior ao 2.30: a sessão viva e a retomada mostram "Atualize o ambiente …" e o **Enviar** fica desligado; a sessão nova continua.
7. Na PWA (celular), repita o passo 3. **Esperado:** o envio vai pelo hub; ao retomar, liga o Remote Control.

## 31. Pipeline e discussões do MR do GitLab (#134)

Pré-requisito: hub 1.31 e ambiente 2.31; um projeto Jira + GitLab de teste (por exemplo `acme/acme-web` em `gitlab.example.com`) com ambiente de sync atribuído. Abra um MR de uma issue com um job do pipeline que falhe e deixe duas discussões sem resolver: uma de um membro developer ou acima, num arquivo, e outra geral do MR, de uma conta que não é membro (ou é reporter). Rode **Sincronizar agora** no ambiente de sync.

1. Na tela **Projeto**, abra a issue. **Esperado:** a seção "Checks e review" com o MR (`MR !N`), "N checks, 1 falhou", o job falho em primeiro com "Ver log"; a discussão do membro marcada, a outra desmarcada, com a marca "externo", em "(comentários gerais do MR)" e "geral" no lugar da linha.
2. Clique **Ver log**. **Esperado:** as últimas linhas do log do job, lidas agora pelo ambiente de sync. Com o ambiente de sync offline, a mensagem de erro do canal.
3. Com o hub 1.30, o job falho mostra só "Ver no GitLab ↗".
4. Resolva a discussão do membro e rode o sync. **Esperado:** ela some da revisão.
5. Na sessão do agente da issue, peça `pr_feedback` e `pr_check_log` do job falho. **Esperado:** os mesmos checks e discussões, sem nota de "GitLab ainda não entra no espelho", e o fim do log.

## 32. Recursos do ambiente (#381)

Pré-requisito: um ambiente com o `ctowerd` na versão com o `env.resources` (protocolo 2.32) e uma sessão viva.

1. No detalhe do ambiente, clique **Recursos** (ou, na paleta, `disco <ambiente>`). **Esperado:** os cartões **Sistema** (SO, kernel, arquitetura, máquina e "Ligada há"; no WSL, "Máquina virtual do WSL: …"), **CPU** (barra de uso, núcleos e load average), **Memória** (barra de usada e total, o disponível e o swap) e **Discos** (uma barra por volume, com os papéis worktrees, config, docs ou raiz).
2. **Uso pelo Control Tower**: worktrees, `target/`, transcripts e o total, com "Medido há X". Logo depois de subir o daemon, aparece "Ainda não medido…". **Abrir a limpeza de <ambiente> ›** abre Manutenção › Limpeza.
3. **Sessões**: uma linha por sessão viva, da que usa mais memória para a que usa menos, com processos, CPU e memória. Clicar na sessão abre o terminal dela.
4. Deixe a seção aberta e rode algo pesado na máquina (`yes > /dev/null`). **Esperado:** a CPU sobe em até 5 s. Troque de aba no app ou minimize a janela e volte. **Esperado:** os números se atualizam assim que a seção volta à tela, sem esperar os 5 s.
5. Com um ambiente numa versão anterior: **Esperado:** "Este ambiente não informa os recursos da máquina: atualize o ambiente para ver os recursos" e **Ir para Atualização ›**.
6. Na PWA, a seção **Recursos** fica habilitada e mostra o mesmo, pelo hub. Os atalhos para Limpeza e Atualização viram "… fica no app desktop".

## 33. Recursos de todos os ambientes e do hub (#382)

Pré-requisito: o hub na versão com o `hub.resources.get` (hub 1.32), um ambiente que já mandou o retrato dos recursos e, se possível, outro numa versão anterior.

1. Abra **Manutenção › Visão geral** (ou, na paleta, `recursos` ou `disco`). **Esperado:** a tabela **Recursos**, com uma linha por ambiente e uma para o **Hub**: o disco livre do volume dos worktrees (no hub, o do `hub.db`), com o ponto de montagem; a memória usada em %; o load do último minuto (com o de 5 e 15 min abaixo); e a idade do retrato ("há 3 min"). Nenhum ambiente é chamado: os números vêm do hub.
2. Um disco abaixo de 15% ou de 20 GB livres aparece com "· aviso" e, abaixo de 5% ou de 5 GB, com "· crítico"; a memória, a partir de 90% e de 97%. A linha ganha a marca da cor do pior tom.
3. O ambiente numa versão anterior (ou com `[resources].report_interval_minutes = 0`) aparece com "—" e "sem retrato no hub: ambiente anterior ou envio desligado"; sem hub, lido direto, com "atualize para ver os recursos". Com o hub numa versão anterior, a linha do Hub diz "atualize o hub para ver os recursos".
4. Clique numa linha de ambiente. **Esperado:** abre "<ambiente> · Recursos". Clique na linha do Hub. **Esperado:** abre **Hub › Recursos**.
5. **Hub › Recursos** (grupo Operação, ou `recursos hub` na paleta) mostra os cartões Sistema, CPU, Memória e Discos da máquina do `cthubd`, com o papel **dados** no volume do `hub.db`, e se atualiza a cada 5 s enquanto está na tela.
6. Desligue o hub (ou abra o app sem hub). **Esperado:** a tabela da Manutenção mostra só os ambientes conectados direto, lidos agora pelo `env.resources`, sem a linha do Hub e com "Sem hub conectado: …".
7. Na PWA, **Hub › Recursos** fica habilitada e mostra o mesmo; o atalho para a atualização do hub vira "A atualização fica no app desktop".

## 34. Caminhos sensíveis no PR (#127)

Pré-requisito: hub 1.37 com a integração do GitHub ligada e um projeto GitHub de teste (por exemplo `acme/acme-web`).

1. Em **Configurações do projeto › Geral › Caminhos sensíveis**, salve `.github/workflows/`. Abra um PR de uma issue que altere `.github/workflows/ci.yml` e rode **Sincronizar agora**. **Esperado:** "Este PR altera: .github/workflows/ci.yml" na tela da issue, no cartão **Revisões** e na **Revisão**.
2. **Esperado:** "Marcar como revisada" desabilitado até abrir a lista do aviso. Faça um push novo no PR e sincronize: a lista precisa ser aberta de novo.
3. Salve a lista vazia. **Esperado:** o aviso some.

## 35. Ideias das Discussions (#128)

Pré-requisito: hub 1.38 e um repositório GitHub de teste com Discussions, duas discussions na categoria Ideas e um token com escrita. Os passos publicam comentários e uma issue nele.

1. Rode **Sincronizar este projeto** e abra **Hub › Propostas do gestor**. **Esperado:** as duas ideias em **Ideias das Discussions**, com os votos, e o contador da seção.
2. **Aprovar…** numa delas, mude o título e crie. **Esperado:** issue com o rótulo de aprovação e o link da discussion, e a discussion com o comentário.
3. **Rejeitar…** na outra, com o motivo. **Esperado:** motivo comentado e discussion fechada.
4. Troque a conexão por um token de uma conta sem escrita e sincronize. **Esperado:** aprovar e rejeitar desabilitados, com o motivo.
