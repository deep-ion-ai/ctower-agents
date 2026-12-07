# Contribuindo

Obrigado pelo interesse no Control Tower. Este guia explica como propor uma ideia e, para os colaboradores, como implementar uma mudança.

**Issues e pull requests são só de colaboradores.** Quem não é colaborador participa pelas [Discussions](https://github.com/deep-ion-ai/ctower-agents/discussions).

**Vulnerabilidade de segurança não vai em discussion nem em issue:** use o relato privado descrito no [`SECURITY.md`](SECURITY.md).

## Propor uma ideia

1. Procure em [Discussions → Ideas](https://github.com/deep-ion-ai/ctower-agents/discussions/categories/ideas) uma ideia parecida. Se existir, vote nela e comente.
2. Senão, [abra uma discussion em Ideas](https://github.com/deep-ion-ai/ctower-agents/discussions/new?category=ideas) com o problema, a proposta, as alternativas e o impacto. Um bug que não seja de segurança também começa por ali.
3. Dúvidas de instalação e uso vão em [Q&A](https://github.com/deep-ion-ai/ctower-agents/discussions/categories/q-a).

O repositório é público: não publique tokens, dados pessoais nem dados de outros projetos. Use exemplos fictícios (`acme-web`, `ACME-123`, `jira.example.com`).

## Da ideia à issue

- **Análise:** um mantenedor avalia o problema, o encaixe no desenho do projeto, o custo de manter e o risco. Os votos ajudam a priorizar, mas não aprovam sozinhos, e não há prazo garantido. Pode haver perguntas na discussion, e uma ideia pode ser recusada.
- **Issue:** só ideia analisada e aceita vira issue, aberta por um colaborador com um dos templates (feature, bug ou épico) e o link da discussion, ou criada ao aprovar a ideia em Hub › Propostas do gestor, já com o rótulo.
- **Aprovação:** a issue pronta para implementar recebe o rótulo de aprovação do projeto (padrão `aprovada`). O Control Tower pode exigir esse rótulo para iniciar a sessão de um agente ([`docs/hub.md`](docs/hub.md)). Cada sub-issue de um épico precisa do seu.

## Implementar (colaboradores)

1. Parta de uma issue aprovada.
2. Crie a branch a partir da `develop` (`feat/123-descricao`, `fix/123-descricao`). A sub-issue de um épico sai da branch do épico (`wip/...`) e volta para ela.
3. Abra o PR contra a branch de origem. A `main` só recebe o merge `develop → main`, que dispara a release.
4. O CI roda nos runners do GitHub; veja [`docs/ci.md`](docs/ci.md).

## Commits

Usamos [Conventional Commits](https://www.conventionalcommits.org/pt-br/) (`feat:`, `fix:`, `docs:`, `chore:`, `test:`), porque o `release-please` gera as versões e o `CHANGELOG.md` a partir deles. Referencie a issue no corpo (`closes #123`).

## Antes de enviar o PR

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

cd ui
npm ci
npm run typecheck
npm test
```

Se você mudar tipos Rust expostos à UI, regenere e inclua os tipos TypeScript:

```sh
cargo test -p ct-server --features ts --locked export_ts
cargo test -p cthubd --features ts --locked export_ts
```

Não altere as versões à mão nem edite o `CHANGELOG.md`: o PR de release faz isso. O processo completo de publicar uma versão está em [`docs/release.md`](docs/release.md).

## App desktop e UI web (`ui/`)

- **Frontend:** `cd ui && npm ci && npm test` (vitest) e `npm run typecheck`. Os tipos do protocolo do ambiente em `ui/src/protocol/gen` são gerados com `cargo test -p ct-server --features ts export_ts`, e os do `/ws` do hub em `ui/src/protocol/hub-gen` com `cargo test -p cthubd --features ts export_ts`; o CI falha se estiverem desatualizados.
- **Lado Rust do app:** `cargo test --manifest-path ui/src-tauri/Cargo.toml` (fora do workspace; no Linux precisa de `libwebkit2gtk-4.1-dev`).
- **Rodar o app em desenvolvimento:** `cd ui && npx tauri dev`. Pré-requisitos de cada sistema e como gerar os pacotes: [`docs/app.md`](docs/app.md).
- **Roteiro de teste manual:** [`docs/ui-roteiro-manual.md`](docs/ui-roteiro-manual.md).

## Documentação

O índice da documentação está em [`docs/README.md`](docs/README.md). O desenho do sistema está em `docs/superpowers/specs/`, a operação do ambiente em [`docs/ambiente.md`](docs/ambiente.md), a do hub em [`docs/hub.md`](docs/hub.md), o CI em [`docs/ci.md`](docs/ci.md) e a publicação de versões em [`docs/release.md`](docs/release.md). Mudanças de comportamento devem atualizar o documento correspondente.

## Licença

Ao contribuir, você concorda que sua contribuição será licenciada sob a [Apache-2.0](LICENSE).
