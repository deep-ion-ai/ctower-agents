import type { Available } from "../protocol/gen";
import { branchWarning, refKind } from "./channel";

const seen = (ref: string, ref_kind?: Available["ref_kind"]): Available => ({
  ref,
  ref_kind,
  build: { version: "1.0.0", commit: "a" },
  relation: "same",
  update_available: false,
  commits: [],
  behind: null,
  checked_at: 0,
});

test("tipo do canal pelo nome, sem verificação", () => {
  expect(refKind("release")).toBe("release");
  for (const r of ["main", "develop", "release/1.2", "refs/heads/release"]) expect(refKind(r), r).toBe("branch");
  for (const r of ["v1.2.0", "1.2.0", "refs/tags/estavel", "a".repeat(40)]) expect(refKind(r), r).toBe("fixed");
});

test("a verificação do mesmo canal vale mais que o nome", () => {
  expect(refKind("estavel", seen("estavel", "fixed"))).toBe("fixed");
  expect(refKind("1.2", seen("1.2", "branch"))).toBe("branch");
  // Verificação de outro canal ou de um daemon antigo (sem `ref_kind`).
  expect(refKind("develop", seen("release", "release"))).toBe("branch");
  expect(refKind("main", seen("main"))).toBe("branch");
});

test("o aviso só aparece na branch", () => {
  expect(branchWarning("develop")).toBe("Seguindo a branch develop: cada merge vira atualização.");
  expect(branchWarning("refs/heads/release")).toContain("a branch release:");
  expect(branchWarning("release")).toBeNull();
  expect(branchWarning("v1.2.0")).toBeNull();
});
