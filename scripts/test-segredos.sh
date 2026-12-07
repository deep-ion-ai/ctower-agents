#!/usr/bin/env bash
# Teste do scripts/segredos.sh e do .gitleaks.toml (docs/ci.md, issue #123):
# num repositório temporário, um commit com token de exemplo, `customfield_`
# fora da lista, e-mail e host de terceiros tem de falhar, e um com só valores
# de exemplo tem de passar. Os valores sensíveis são montados em pedaços para
# este arquivo não ser achado pela própria varredura.
set -euo pipefail
raiz="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
# Um download só para todas as chamadas (a menos que GITLEAKS_BIN já aponte um).
export GITLEAKS_DIR="${GITLEAKS_DIR:-$tmp/bin}"
cd "$tmp"

git init -q -b main .
git config user.email "teste@example.com"
git config user.name "Teste"
cp "$raiz/.gitleaks.toml" .gitleaks.toml
git add .gitleaks.toml
git commit -qm "base"
base="$(git rev-parse HEAD)"

falhas=0
confere() { # descrição, esperado (0 passa, 1 falha), intervalo, [texto que o log tem de ter]
  local desc="$1" esperado="$2" faixa="$3" texto="${4:-}" saida rc=0
  saida="$(SEGREDOS_REPO="$tmp" bash "$raiz/scripts/segredos.sh" "$faixa" 2>&1)" || rc=$?
  if [ "$rc" != "$esperado" ] || { [ -n "$texto" ] && ! grep -q -- "$texto" <<<"$saida"; }; then
    echo "FALHOU: $desc (saída $rc, esperado $esperado)" >&2
    echo "$saida" >&2
    falhas=$((falhas + 1))
  else
    echo "ok: $desc"
  fi
}
commita() { git add -A && git commit -qm "$1" && git rev-parse HEAD; }

# Só valores de exemplo: passa.
cat > ok.md <<'EOT'
Campo `customfield_10001`, projeto ACME, fulano@example.com, https://jira.example.com/browse/ACME-1
EOT
ok="$(commita "só exemplos")"
confere "valores de exemplo passam" 0 "$base..$ok"

# Token de exemplo (valor aleatório com o formato de um PAT do GitHub).
tok="ghp_$(head -c 200 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 36)"
echo "token = \"$tok\"" > token.txt
t1="$(commita "token")"
confere "token de exemplo falha" 1 "$ok..$t1" "github-pat"

# customfield_ fora da lista.
echo 'campo: customfield_''12345' > campo.md
t2="$(commita "campo")"
confere "customfield_ fora da lista falha" 1 "$t1..$t2" "ctower-customfield-fora-da-lista"

# E-mail e host de terceiros.
echo 'contato: fulana@''empresa-real.net' > mail.md
t3="$(commita "mail")"
confere "e-mail fora de example.com falha" 1 "$t2..$t3" "ctower-email-fora-de-exemplo"
echo 'url: https://''jira.empresa-real.net/browse/X-1' > host.md
t4="$(commita "host")"
confere "host fora da lista falha" 1 "$t3..$t4" "ctower-host-fora-da-lista"

# Só os commits da faixa são varridos: o token antigo fica de fora.
echo "ajuste" >> ok.md
t5="$(commita "limpo")"
confere "faixa sem achado passa, mesmo com achado antigo" 0 "$t4..$t5"
confere "histórico todo acha o token" 1 "" "github-pat"

# Faixa que o git não resolve é erro, nunca "sem achados".
confere "faixa inválida falha" 2 "0123456789abcdef0123456789abcdef01234567..$t5"

# Exceção versionada: o fingerprint em .gitleaksignore silencia o achado.
fp="$(SEGREDOS_REPO="$tmp" bash "$raiz/scripts/segredos.sh" "$ok..$t1" 2>&1 | sed -n 's/^Fingerprint: *//p' | head -1)" || true
[ -n "$fp" ] || { echo 'FALHOU: sem fingerprint no log' >&2; exit 1; }
echo "$fp" > .gitleaksignore
t6="$(commita "exceção")"
confere "fingerprint em .gitleaksignore silencia o achado" 0 "$ok..$t1"

# O que só existe no commit de merge também é varrido: na resolução de um
# conflito, num arquivo novo e num merge de três pais.
git switch -qc lado "$t6"
echo "lado" > conflito.md
lado="$(commita "lado")"
git switch -q main
echo "main" > conflito.md
m0="$(commita "main")"
junta() { # arquivo e conteúdo que só o merge tem, depois as branches
  local arq="$1" texto="$2"
  shift 2
  git merge -q --no-ff --no-commit "$@" > /dev/null 2>&1 || true
  echo "$texto" > "$arq"
  git add -A && git commit -qm "merge" && git rev-parse HEAD
}
m1="$(junta conflito.md "resolvido" lado)"
confere "merge sem achado passa" 0 "$m0..$m1"
git reset -q --hard "$m0"
m2="$(junta conflito.md 'campo: customfield_''12345' lado)"
confere "achado na resolução do conflito falha" 1 "$m0..$m2" "ctower-customfield-fora-da-lista"
for b in a b; do
  git switch -qc "polvo-$b" "$lado"
  echo "$b" > "polvo-$b.md"
  commita "polvo $b" > /dev/null
done
git switch -qc polvo "$lado"
echo "polvo" > polvo-c.md
p0="$(commita "polvo")"
m3="$(junta novo.md 'campo: customfield_''12345' polvo-a polvo-b)"
[ "$(git rev-list --min-parents=3 "$p0..$m3" | wc -l)" -eq 1 ] || { echo 'FALHOU: merge de três pais não montado' >&2; exit 1; }
confere "achado num merge de três pais falha" 1 "$p0..$m3" "ctower-customfield-fora-da-lista"

# O git que falha dentro do gitleaks não vira "sem achados".
printf '#!/bin/sh\n[ "$1" = version ] || echo "1:00PM ERR [git] fatal" >&2\n' > "$tmp/gitleaks-falso"
chmod +x "$tmp/gitleaks-falso"
GITLEAKS_BIN="$tmp/gitleaks-falso" confere "erro do git no gitleaks falha" 2 "$t4..$t5" "não varreu tudo"

[ "$falhas" = 0 ] || { echo "$falhas teste(s) falharam" >&2; exit 1; }
echo "segredos: tudo certo"
