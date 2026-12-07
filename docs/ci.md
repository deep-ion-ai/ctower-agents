# CI: quando cada job roda e quais runners usa

O CI roda nos **runners hospedados do GitHub**, grátis em repositório público: `ubuntu-22.04` (Linux x86_64) e `macos-15` (Apple Silicon). Não há Windows. Runners próprios continuam possíveis por variável do repositório (veja "Escolher o runner"), mas só em repositório privado.

Quem decide o que roda é o workflow reutilizável `gate.yml`, chamado pelo job `changes` do `ci.yml` e do `ui.yml` (issue #45). Ele classifica o evento num escopo, pelo par de branches do PR e não pelos arquivos, e só nos demais PRs aplica os filtros de path. As saídas dele são uma por job: `rust`, `web` e `tauri`.

| Escopo | Quando |
|---|---|
| `promotion` | PR `develop → main` |
| `release` | PR do release-please (`release-please--branches--main`) e PR de back-merge `main → develop` |
| `full` | push na `develop` e disparo manual (`workflow_dispatch`) |
| `paths` | demais PRs (para `develop`, `wip/*`...), conforme os arquivos mudados |
| `none` | qualquer outro evento, como o `ui` chamado pelo `release` no push da `main` |

| Evento | `versions` | `rust` Linux (com tipos TS) | `rust` macOS | `web` | `macos` (Tauri) |
|---|---|---|---|---|---|
| PR para `wip/*` ou `develop` | sim | conforme os arquivos | conforme os arquivos | conforme os arquivos | não |
| Push na `develop` | sim | sim | sim | sim | não |
| PR `develop → main` | sim | sim | sim | sim | sim |
| Push na `main` | não roda (`ci` e `ui` não disparam) | não | não | não | não |
| PR do release-please e back-merge `main → develop` | sim | não | não | não | não |
| Release (`ui` chamado pelo `release`, ou disparo manual do `ui` com `tag`) | — | — | — | sim | sim, gera o app e publica a release |
| Disparo manual (`workflow_dispatch`) | sim | sim | sim | sim | sim |

O `release.yml` continua rodando no push da `main` (release-please, `lockfiles`, `cthubd`, `envbins`, `publish` e `back-merge`).

O que cada corte deixa de verificar:

- **Push na `main`**: a `main` só recebe o PR `develop → main` e o PR de release. A árvore do commit de merge é a do *merge ref* que o PR já testou. Ela só seria diferente se um PR de release fosse mesclado no meio, e ele só mexe em versão. O commit de release é conferido pelo `check-versions.py` do job `lockfiles` e pelo `versions` do PR de release, e o `cthubd`, o `envbins` e o `publish` compilam a tag com `--locked`. O `rust-cache` da `main` deixa de ser gravado; os PRs para a `main` leem o da `develop`, que é a branch padrão.
- **PR do release-please e back-merge**: o código já passou pelo `develop → main`. O commit de release só mexe em versão, `CHANGELOG.md` e lockfiles, que é o que o `versions` confere. Pelos arquivos, esses PRs casariam com os filtros (`Cargo.toml`, `ui/**`) e rodariam tudo de novo.
- **macOS**: o `rust` no macOS roda em todo PR que mexe em Rust e no push na `develop`, então os problemas de plataforma aparecem antes do `develop → main`. O app Tauri (`ui/src-tauri`: fmt, clippy e testes) só roda no `develop → main`, no disparo manual e na release.

A `develop` exige os checks listados em [Proteções do repositório](#proteções-do-repositório). A `main` não exige nenhum.

O job `rust` também roda o `scripts/provision/test-provision.sh`, que executa o `provision.sh --hub --env` com HOME temporário e `sudo`, `systemctl` e `cargo` falsos (usa os binários de `target/debug`). O teste confere que o ambiente sai ligado ao hub local (o token gravado vale no `/sync/config` de um `cthubd` de verdade) e que rodar de novo não muda nada. Ele também roda à mão, sem tocar no sistema: `cargo build -p cthubd -p ctowerd -p ctower && scripts/provision/test-provision.sh`. Mudanças em `scripts/provision/**` e `packaging/**` disparam o job. O job também roda o `docker/autonomo/test-entrypoint.sh` (entrypoint do ambiente autônomo, #179, com HOME temporário e `ctowerd`, `claude` e `gh` falsos), e mudanças em `docker/autonomo/**` também o disparam.

O job `cthubd` do `release` (`release.yml`) compila o hub na tag e anexa `cthubd-vX.Y.Z-<arch>-linux.tar.gz` e o `.sha256` à release em rascunho, antes do `publish`. O `publish` (o workflow `ui`, que tira a release do rascunho) depende dele. Se o job `cthubd` falhar, a release fica em rascunho, sem o app. Corrija a causa (falha de build, runner indisponível) e rode **Re-run failed jobs** no run do `release`: o job reenvia o binário com `--clobber`, e em seguida o `publish` roda. Não crie tag nem release à mão. Ele roda no `ubuntu-22.04`, então o binário exige glibc 2.35 ou mais nova (Ubuntu 22.04 em diante). O job `envbins` anexa `ctower-env-vX.Y.Z-<arch>-<os>.tar.gz` (+ `.sha256`) com `ctowerd`, `ctower` e a unidade de serviço, para macOS aarch64 (`macos-15`) e Linux x86_64; `provision.sh --env` e `ctower update` os usam, com `cargo install` de fallback (`--from-source` força). Não há binário do hub para macOS; num Mac, o hub é compilado localmente (`docs/hub.md`).

Um job que não roda aparece como *skipped*, não como pendente. Quando um PR mexer em código de plataforma (PTY, área de transferência, abrir URL), dispare as plataformas à mão antes de mesclar:

```sh
gh workflow run ci --ref <branch>
gh workflow run ui --ref <branch>
```

## Lint de processos externos

O job `processos` do `ci.yml` roda `scripts/lint-processos.sh` em todo PR. Ele falha com `Command::new` fora de `crates/ct-proc` e `crates/ct-pty` e da lista de exceções do próprio script (cada uma com o motivo). Todo processo do daemon sai por `ct_proc` (prazo, `stdin` nulo, sessão e grupo próprios); o git passa por `ct_git`, com prazos em `git_local_timeout_secs` e `git_network_timeout_secs` (`docs/ambiente.md`). Código de teste (`tests/` e o trecho depois de `#[cfg(test)]`) fica de fora. Uma exceção sem `Command::new` também falha, para a lista não envelhecer.

## Varredura de segredos

O job `segredos` do `ci.yml` roda em todo PR e em todo push na `develop`, em qualquer escopo (inclusive no PR de release), e falha se o diff trouxer um segredo ou um dado de outro projeto. Ele usa o [gitleaks](https://github.com/gitleaks/gitleaks) do release oficial, com versão e sha256 fixos no `scripts/segredos.sh`, roda com `contents: read`, sem nenhum secret, e não deixa o token do checkout no clone.

- **O que é varrido:** só os commits novos (`base..head` do PR, `before..sha` do push). No disparo manual (`workflow_dispatch`), o histórico todo. Nos commits de merge, só o que eles têm além da junção automática dos pais, como a resolução de um conflito (`--remerge-diff`, git 2.35+). O valor do achado sai mascarado no log (o repositório é público).
- **Regras do gitleaks:** as padrão (tokens do GitHub, GitLab, Anthropic, chaves privadas etc.).
- **Regras do projeto** (`.gitleaks.toml`), alinhadas à regra "nada de dados de outros projetos":

  | Regra | Barra | Passa |
  |---|---|---|
  | `ctower-customfield-fora-da-lista` | `customfield_NNNNN` | só os IDs fictícios da lista na regra |
  | `ctower-email-fora-de-exemplo` | e-mail | `example.com`, `exemplo.com` (e subdomínios), TLDs reservados (`.test`, `.local`, `.invalid`, `.example`), `git@github.com`, `@users.noreply.github.com`, `noreply@anthropic.com` |
  | `ctower-host-fora-da-lista` | URL `http(s)://` com nome com ponto ou IPv4 | os domínios de exemplo acima, `127.0.0.1`, as faixas de teste `192.0.2.x` e `10.0.0.x` e os serviços públicos da lista na regra (GitHub, GitLab, claude.ai, Anthropic etc.) |

  Nomes de um rótulo só (`http://hub:8080`) não são varridos.
- **Falso positivo:** vai para uma exceção versionada, revisada no PR. Valor fictício de fixture: uma linha em `regexes` (da regra, ou do allowlist de tokens fictícios). Achado de commit antigo: o fingerprint (impresso no log do achado) numa linha do `.gitleaksignore`. Nunca desligue o job nem use `[skip ci]`.
- **Rodar local:** `bash scripts/segredos.sh` varre o histórico todo; `bash scripts/segredos.sh origin/develop..HEAD`, só a sua branch. Fora do Linux x86_64, aponte `GITLEAKS_BIN` para um gitleaks 8.30.1.
- **Testes das regras:** `bash scripts/test-segredos.sh` (roda também no job) prova, num repositório temporário, que um token, um `customfield_` fora da lista, um e-mail e um host de terceiros falham e que valores de exemplo passam.
- **Atualizar o gitleaks:** troque `GITLEAKS_VERSION` e `GITLEAKS_SHA256_LINUX_X64` no `scripts/segredos.sh` (o sha256 está no `*_checksums.txt` do release).

O job bloqueia o merge na `develop` pelo `ci-ok` (veja [Checks exigidos na `develop`](#checks-exigidos-na-develop)).

## App de teste de uma branch

Para testar o app de uma branch antes do merge (ex.: a de um épico), sem criar tag nem release:

```sh
gh workflow run ui --ref <branch> -f preview=true
gh run download <run-id> -n control-tower-macos-preview -D <pasta>
```

O job `macos` gera o `.dmg` sem os artefatos do updater e o deixa como artefato `control-tower-macos-preview` do run (14 dias). A versão é a do `tauri.conf.json`. Como o app não é notarizado, na primeira abertura libere-o em Ajustes do Sistema → Privacidade e Segurança, ou rode `xattr -dr com.apple.quarantine "/Applications/Control Tower.app"`.

## PR de release (release-please)

O release-please abre o PR de release com o `GITHUB_TOKEN`, e o job `back-merge` abre o PR `main → develop` da mesma forma. Os runs de `ci` e `ui` que eles disparam ficam em *action_required* e só rodam se alguém aprovar na aba Checks. No PR de release (base `main`) nenhum é exigido (issue #159). No back-merge (base `develop`) os checks são exigidos: aprove os runs antes de mesclar (o `ctower release merge-back` já faz isso). Enquanto ninguém aprova, o `ci-ok` e o `ui-ok` não são criados e o merge fica bloqueado. Aprovados (escopo `release`), rodam o `changes`, o `versions`, o `processos` e o `segredos`; o `rust`, o `web` e o `macos` são pulados, e o `ci-ok` e o `ui-ok` ficam verdes. O job `lockfiles` do `release` já roda o `scripts/check-versions.py` na branch do PR depois de sincronizar os lockfiles. Por isso, um `versions` aprovado antes desse commit pode falhar; basta rodá-lo de novo depois.

Se a `main` passar a exigir checks, exclua o PR de release da regra ou reavalie dar ao release-please um token que dispare o CI (GitHub App ou PAT). Hoje, o épico #140 decidiu não usar nenhum dos dois.

O teste `provision.sh --env sem Rust (asset da release)` baixa o asset da versão do checkout. Se essa release ainda é rascunho (o commit de release, antes de o `envbins` anexar os assets), ele avisa e é ignorado, como quando a release não existe. Ele volta a valer no push da `develop` depois do back-merge, com a release já publicada.

## Escolher o runner: variáveis do repositório

Cada plataforma lê uma variável. Sem ela, o job usa o runner hospedado do GitHub.

| Variável | Jobs | Sem a variável |
|---|---|---|
| `CI_RUNNER_LINUX` | `changes` (`gate.yml`), `rust` (Linux), `web`, `release` (inclusive o `cthubd`) | `"ubuntu-22.04"` |
| `CI_RUNNER_MACOS` | `rust` (macOS), `macos` (Tauri), `envbins` (macOS) | `"macos-15"` |

O valor é **JSON**: um label entre aspas ou uma lista de labels que o runner precisa ter. Um valor que não seja JSON válido (ex.: `macos` sem aspas) quebra o workflow.

## Segurança em repositório público

- **Não registre runner self-hosted** num repositório público: o runner executa o código de qualquer PR, inclusive de forks, com acesso à rede e aos arquivos da máquina. Use as variáveis acima apenas em repositório privado.
- Em *Settings → Actions → General → Fork pull request workflows*, exija aprovação para colaboradores externos.
- PRs de fork não recebem *secrets*. Os secrets `TAURI_SIGNING_PRIVATE_KEY` e `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` só chegam a jobs de `push`, `workflow_dispatch` e release.

## Runners próprios (opcional, só repositório privado)

Registre o runner **no repositório** (Settings → Actions → Runners → *New self-hosted runner*), não na organização. A página mostra o download e o token de registro (vale 1 hora). O runner já recebe os labels `self-hosted`, o sistema (`linux`, `macos`) e a arquitetura; acrescente `ctower` e aponte a variável correspondente:

```sh
gh variable set CI_RUNNER_MACOS --body '["self-hosted","macos","ctower"]'
gh variable set CI_RUNNER_LINUX --body '["self-hosted","linux","ctower"]'
```

Cuidados:
- O runner executa o código de qualquer PR. Rode o serviço com um usuário sem privilégio de administrador (no Linux, um `ghrunner` sem sudo).
- Os workflows usam `cache-bin: false` no `rust-cache` porque, num runner próprio, o `CARGO_HOME` é o do usuário e o pós-job do cache apagaria de `~/.cargo/bin` o que não foi instalado no job (rustup, `ctowerd`, `ctower`).
- Linux: `build-essential`, `pkg-config`, `libssl-dev`, `libwebkit2gtk-4.1-dev`, Git e Python 3.11+; no WSL, o systemd ligado. macOS: Xcode Command Line Tools e rustup; o job `macos` gera só `darwin-aarch64`.
- Um runner desligado deixa os jobs dele na fila.

## Proteções do repositório

Configuração do GitHub (issue #121). Não está em arquivo do repositório: mude em *Settings* ou com `gh api`, e atualize esta seção.

| Item | Estado |
|---|---|
| Criar issues e PRs | só colaboradores (`issueCreationPolicy` e `pullRequestCreationPolicy` = `COLLABORATORS_ONLY`) |
| Secret scanning e push protection | ligados |
| Alertas do Dependabot | ligados; as atualizações de segurança automáticas ficam desligadas (geram PRs) |
| Discussions | ligado; ideias em *Ideas* (com votos), perguntas em *Q&A* |
| Wiki | desligado |
| Ruleset `proteger main e develop` | exige PR; impede deleção e force push |
| Ruleset `checks obrigatorios da develop` | exige `changes / gate`, `versions`, `processos` e `web`; a trocar por `ci-ok` e `ui-ok` (abaixo) |

### Checks exigidos na `develop`

O ruleset deve exigir só dois checks, um por workflow:

| Check | Agrega |
|---|---|
| `ci-ok` | `changes`, `versions`, `processos`, `segredos` e `rust` (Linux e macOS) |
| `ui-ok` | `changes`, `web`, `macos` e `release` |

Os dois rodam sempre (`if: always()`), passam quando cada job agregado terminou verde ou foi pulado e falham se algum falhou ou foi cancelado. Assim, um PR só de docs fica verde, e um teste que falha deixa vermelho o check do workflow dele. O `ui-ok` só é pulado na publicação de release (`ui` com `tag`), que não tem PR.

Não exija os jobs um a um. Os checks de matriz (`rust (linux)`, `rust (macos)`) não existem quando o `rust` é pulado, e um check exigido que não aparece deixa o PR pendente para sempre. Um job novo no `ci.yml` ou no `ui.yml` entra no `needs` do check final, sem mexer no ruleset.

**Troca pendente no ruleset.** Faça só depois que o `ci-ok` e o `ui-ok` estiverem na `develop`; antes disso, todo PR fica pendente. Em *Settings → Rules → Rulesets → checks obrigatorios da develop*, adicione `ci-ok` e `ui-ok` e remova `changes / gate`, `versions`, `processos` e `web`. Até lá, um `rust` ou `segredos` vermelho não bloqueia o merge. Um PR aberto antes disso só ganha os checks com um run novo: atualize a branch dele.

No PR de back-merge `main → develop`, os dois checks só aparecem depois de aprovar os runs (veja [PR de release](#pr-de-release-release-please)).

**PRs abertos por workflow.** O release-please e o `back-merge` abrem PRs com o `GITHUB_TOKEN`. Se, com a restrição a colaboradores, o job `release-please` ou o `back-merge` falhar ao criar o PR, volte a política de PRs para `all` (*Settings → General → Features → Pull requests*) e registre a decisão.
