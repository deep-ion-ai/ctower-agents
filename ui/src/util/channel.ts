// Canal de atualização do daemon e do hub (`update_ref`, #125).
import type { Available, RefKind } from "../protocol/gen";

/** Canal padrão: a última release publicada (nem rascunho, nem pre-release). */
export const RELEASE = "release";

/**
 * O que o canal segue. Vale o que a última verificação viu no git; sem ela
 * (canal recém-trocado, daemon antigo), o nome: versão ou commit é fixo, o
 * resto é branch.
 */
export function refKind(ref: string, available?: Available | null): RefKind {
  if (available?.ref === ref && available.ref_kind) return available.ref_kind;
  if (ref === RELEASE) return "release";
  return /^(refs\/tags\/|v?\d+\.\d+|[0-9a-f]{40}$)/.test(ref) ? "fixed" : "branch";
}

/** Aviso do canal que é uma branch; `null` nos outros. */
export function branchWarning(ref: string, available?: Available | null): string | null {
  if (refKind(ref, available) !== "branch") return null;
  return `Seguindo a branch ${ref.replace(/^refs\/heads\//, "")}: cada merge vira atualização.`;
}
