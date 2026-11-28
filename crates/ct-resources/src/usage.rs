//! Quanto o Control Tower ocupa no disco (#378): worktrees, `target/` e
//! transcripts.
//!
//! Medir é caro (varre as pastas), então quem usa mede em segundo plano e
//! guarda o último [`CtUsage`]; a leitura só devolve esse valor.
//!
//! As três categorias são disjuntas e somam o total: o `target/` da raiz de
//! cada worktree conta em `target`, e não em `worktrees`. O tamanho é o
//! alocado no disco (como o `du`), sem seguir links simbólicos.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Uso do disco pelo Control Tower, da última medição.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CtUsage {
    /// Worktrees das sessões, sem os `target/`, em bytes.
    pub worktrees: u64,
    /// Os `target/` na raiz de cada worktree, em bytes.
    pub target: u64,
    /// Transcripts das sessões (os do agente e os backups), em bytes.
    pub transcripts: u64,
    /// Quando a medição terminou (ms desde a época).
    pub measured_at: i64,
    /// Quanto a medição levou, em ms.
    pub duration_ms: u64,
}

/// O que medir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsagePaths {
    /// Raiz das worktrees.
    pub worktrees_root: PathBuf,
    /// Pastas de transcripts, somadas inteiras.
    pub transcripts: Vec<PathBuf>,
}

/// Tamanhos medidos, sem o carimbo de tempo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageBytes {
    pub worktrees: u64,
    pub target: u64,
    pub transcripts: u64,
}

/// Mede agora (varre o disco). Pasta ausente conta zero.
pub fn measure(paths: &UsagePaths) -> UsageBytes {
    let (worktrees, target) = worktrees_usage(&paths.worktrees_root);
    let mut seen: Vec<&Path> = Vec::new();
    let mut transcripts = 0u64;
    for dir in &paths.transcripts {
        // A mesma pasta duas vezes contaria em dobro.
        if seen.contains(&dir.as_path()) {
            continue;
        }
        seen.push(dir);
        transcripts = transcripts.saturating_add(disk_usage(dir));
    }
    UsageBytes {
        worktrees,
        target,
        transcripts,
    }
}

/// `(worktrees, target)` sob `root`: um `target/` só conta como tal na raiz
/// de uma worktree (pasta com `.git`, arquivo ou pasta).
pub fn worktrees_usage(root: &Path) -> (u64, u64) {
    let mut out = (0u64, 0u64);
    walk_worktrees(root, &mut out);
    out
}

fn walk_worktrees(dir: &Path, out: &mut (u64, u64)) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let entries: Vec<fs::DirEntry> = rd.flatten().collect();
    let is_worktree = entries.iter().any(|e| e.file_name() == ".git");
    for e in entries {
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if is_worktree && e.file_name() == "target" {
                out.1 = out.1.saturating_add(disk_usage(&e.path()));
            } else if is_worktree {
                out.0 = out.0.saturating_add(disk_usage(&e.path()));
            } else {
                walk_worktrees(&e.path(), out);
            }
        } else if let Ok(m) = e.metadata() {
            out.0 = out.0.saturating_add(allocated(&m));
        }
    }
}

/// Tamanho alocado de uma pasta (ou arquivo), sem seguir links simbólicos;
/// ausente = 0.
pub fn disk_usage(path: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !m.is_dir() {
        return allocated(&m);
    }
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => disk_usage(&e.path()),
            Ok(_) => e.metadata().map(|m| allocated(&m)).unwrap_or(0),
            Err(_) => 0,
        })
        .fold(0u64, u64::saturating_add)
}

#[cfg(unix)]
fn allocated(m: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    // `st_blocks` é sempre em unidades de 512 bytes.
    m.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated(m: &fs::Metadata) -> u64 {
    m.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; bytes]).unwrap();
    }

    #[test]
    fn separa_target_da_raiz_da_worktree() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("wt");
        let wt = root.join("acme-web").join("feat__1-x");
        file(&wt.join(".git"), 10);
        file(&wt.join("src/main.rs"), 8192);
        file(&wt.join("target/debug/app"), 64 * 1024);
        // Um `target/` mais fundo é código, não build da raiz.
        file(&wt.join("docs/target/x.md"), 4096);
        let (worktrees, target) = worktrees_usage(&root);
        assert!(target >= 64 * 1024, "{target}");
        assert!(worktrees >= 8192 + 4096, "{worktrees}");
        assert!(worktrees < target, "{worktrees} {target}");
        assert_eq!(
            worktrees + target,
            disk_usage(&root),
            "as duas categorias somam a pasta inteira"
        );
    }

    #[test]
    fn pasta_sem_git_nao_tem_target() {
        let d = tempfile::tempdir().unwrap();
        file(&d.path().join("solta/target/x"), 4096);
        let (worktrees, target) = worktrees_usage(d.path());
        assert_eq!(target, 0);
        assert!(worktrees >= 4096);
    }

    #[test]
    fn ausente_conta_zero() {
        let d = tempfile::tempdir().unwrap();
        let none = d.path().join("nao-existe");
        assert_eq!(worktrees_usage(&none), (0, 0));
        assert_eq!(disk_usage(&none), 0);
        let m = measure(&UsagePaths {
            worktrees_root: none.clone(),
            transcripts: vec![none],
        });
        assert_eq!(m, UsageBytes::default());
    }

    #[cfg(unix)]
    #[test]
    fn nao_segue_links_simbolicos() {
        let d = tempfile::tempdir().unwrap();
        file(&d.path().join("grande/x"), 256 * 1024);
        let dir = d.path().join("medida");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(d.path().join("grande"), dir.join("link")).unwrap();
        assert!(disk_usage(&dir) < 256 * 1024);
    }

    #[test]
    fn transcripts_somam_sem_repetir_pasta() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        let b = d.path().join("b");
        file(&a.join("1.jsonl"), 4096);
        file(&b.join("2.jsonl"), 4096);
        let one = measure(&UsagePaths {
            worktrees_root: d.path().join("wt"),
            transcripts: vec![a.clone()],
        })
        .transcripts;
        let m = measure(&UsagePaths {
            worktrees_root: d.path().join("wt"),
            transcripts: vec![a.clone(), b, a],
        });
        assert!(one >= 4096);
        assert_eq!(m.transcripts, 2 * one);
    }
}
