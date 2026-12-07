#!/usr/bin/env bash
# Varredura de segredos e de dados de outros projetos (docs/ci.md, issue #123).
#
# Uso: scripts/segredos.sh [INTERVALO]
#
#   INTERVALO  faixa do git (`base..head`): só os commits dela são varridos, que
#              é o diff de um PR ou de um push. Sem argumento (ou com a faixa
#              vazia, como o push de uma branch nova), varre o histórico todo.
#
# Roda o gitleaks com o .gitleaks.toml da raiz (regras do projeto e exceções) e
# o .gitleaksignore (fingerprints de achados antigos). O valor do achado sai
# mascarado (--redact): o log do CI de um repositório público é público.
#
# O binário vem do release oficial, com versão e sha256 fixos abaixo; para
# atualizar, troque os dois (o sha256 está no *_checksums.txt do release). Para
# usar um gitleaks que você já tem (macOS, por exemplo), aponte GITLEAKS_BIN.
# O job não usa segredos: nada aqui lê token nem chama a API do GitHub.
set -euo pipefail
# SEGREDOS_REPO: outro repositório a varrer (o teste usa um temporário).
cd "${SEGREDOS_REPO:-$(dirname "$0")/..}"

GITLEAKS_VERSION=8.30.1
GITLEAKS_SHA256_LINUX_X64=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb

range="${1:-}"
# Push de branch nova: o `before` do GitHub é só zeros.
case "$range" in 0000000000000000000000000000000000000000..*) range="" ;; esac

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

bin="${GITLEAKS_BIN:-}"
if [ -z "$bin" ]; then
  [ "$(uname -s)-$(uname -m)" = "Linux-x86_64" ] || {
    echo "::error::sem binário fixo para $(uname -s)-$(uname -m); aponte GITLEAKS_BIN para um gitleaks $GITLEAKS_VERSION" >&2
    exit 2
  }
  # GITLEAKS_DIR: pasta onde o binário baixado fica (e é reaproveitado numa
  # segunda chamada, como no teste); sem ela, uma pasta temporária some no fim.
  dir="${GITLEAKS_DIR:-}"
  [ -n "$dir" ] || dir="$tmp"
  mkdir -p "$dir"
  if [ ! -x "$dir/gitleaks" ]; then
    tgz="gitleaks_${GITLEAKS_VERSION}_linux_x64.tar.gz"
    curl -fsSL --retry 3 -o "$dir/$tgz" \
      "https://github.com/gitleaks/gitleaks/releases/download/v${GITLEAKS_VERSION}/$tgz"
    echo "$GITLEAKS_SHA256_LINUX_X64  $dir/$tgz" | sha256sum -c - >&2
    tar -xzf "$dir/$tgz" -C "$dir" gitleaks
  fi
  bin="$dir/gitleaks"
fi

# O gitleaks sai com 0 ("no leaks found") numa faixa que o git não resolve, por
# exemplo um commit que o checkout raso não trouxe: sem esta conferência o job
# passaria sem varrer nada.
if [ -n "$range" ] && ! git rev-list "$range" > /dev/null; then
  echo "::error::faixa $range não resolve neste checkout (use fetch-depth: 0)" >&2
  exit 2
fi

# O `git log -p` omite o diff dos merges: um segredo posto na resolução de um
# conflito passaria. O --remerge-diff (git 2.35+) mostra só o que o merge tem
# além da junção automática dos pais, sem revarrer o que veio da outra branch.
git log -1 --remerge-diff --format= > /dev/null || {
  echo "::error::a varredura dos merges precisa do git 2.35 ou mais novo" >&2
  exit 2
}

# Uma varredura com as opções do `git log` dadas. O gitleaks também sai com 0
# quando o git falha no meio: um erro no log dele é falha da varredura.
varre() {
  local rc=0
  "$bin" git --config .gitleaks.toml --redact --verbose --no-banner --no-color --exit-code 1 \
    --log-opts "$1" . 2> "$tmp/log" || rc=$?
  cat "$tmp/log" >&2
  if [ "$rc" = 0 ] && grep -q ' ERR ' "$tmp/log"; then
    echo "::error::o gitleaks não varreu tudo (erro acima)" >&2
    rc=2
  fi
  return "$rc"
}

echo "gitleaks $("$bin" version): ${range:-histórico todo}" >&2
commits="${range:---full-history --all}"
rc=0
varre "--remerge-diff $commits" || rc=$?
# O --remerge-diff não mostra merge de três ou mais pais: nesses, o diff contra
# cada pai.
# shellcheck disable=SC2086 # `--full-history --all` são duas opções
polvos="$(git rev-list --min-parents=3 $commits)"
if [ -n "$polvos" ]; then
  varre "-m --min-parents=3 $commits" || rc=$?
fi
exit "$rc"
