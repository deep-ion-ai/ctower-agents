//! CPU e memória de uma árvore de processos (#378): a de cada sessão, a
//! partir do PID da PTY.
//!
//! [`ProcessTable`] é pura: recebe a lista de processos (pid, pai, CPU e
//! memória) e soma a árvore de uma raiz. [`ProcessSampler`] tira a lista do
//! SO pelo `sysinfo` e guarda estado, porque a CPU de cada processo sai da
//! diferença entre duas amostras.

use std::collections::{HashMap, HashSet};
#[cfg(feature = "collect")]
use std::time::Instant;

use serde::{Deserialize, Serialize};
#[cfg(feature = "collect")]
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, ThreadKind};

/// Um processo numa amostra.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcSample {
    pub pid: u32,
    /// Processo pai; `None` = sem pai conhecido.
    pub parent: Option<u32>,
    /// CPU em % de um núcleo desde a amostra anterior.
    pub cpu_pct: f32,
    /// Memória residente (RSS), em bytes.
    pub memory: u64,
}

/// Soma de uma árvore de processos.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TreeUsage {
    /// Processos na árvore, a raiz incluída.
    pub processes: u32,
    /// Soma da CPU, em % de um núcleo: passa de 100 com mais de um núcleo
    /// ocupado. `None` = ainda sem duas amostras para calcular.
    pub cpu_pct: Option<f32>,
    /// Soma da memória residente (RSS), em bytes. Páginas compartilhadas
    /// entre os processos contam em cada um.
    pub memory: u64,
}

/// Processos de uma amostra, indexados para somar árvores.
#[derive(Debug, Clone, Default)]
pub struct ProcessTable {
    procs: HashMap<u32, ProcSample>,
    children: HashMap<u32, Vec<u32>>,
    /// A CPU vale (há amostra anterior).
    cpu_ready: bool,
}

impl ProcessTable {
    /// Tabela da lista dada. `cpu_ready = false` = a CPU dos processos ainda
    /// não tem amostra anterior e sai como `None` nas somas.
    pub fn new(samples: impl IntoIterator<Item = ProcSample>, cpu_ready: bool) -> Self {
        let mut procs = HashMap::new();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for s in samples {
            if let Some(parent) = s.parent.filter(|p| *p != s.pid) {
                children.entry(parent).or_default().push(s.pid);
            }
            procs.insert(s.pid, s);
        }
        Self {
            procs,
            children,
            cpu_ready,
        }
    }

    /// Quantos processos a amostra tem.
    pub fn len(&self) -> usize {
        self.procs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.procs.is_empty()
    }

    /// Soma de `root` e de todos os descendentes; `None` = `root` não está
    /// na amostra (o processo já saiu).
    pub fn tree(&self, root: u32) -> Option<TreeUsage> {
        self.procs.get(&root)?;
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        let mut out = TreeUsage::default();
        let mut cpu = 0.0f32;
        while let Some(pid) = stack.pop() {
            // Um pid reaproveitado pode formar ciclo na amostra.
            if !seen.insert(pid) {
                continue;
            }
            let Some(p) = self.procs.get(&pid) else {
                continue;
            };
            out.processes += 1;
            out.memory = out.memory.saturating_add(p.memory);
            if p.cpu_pct.is_finite() && p.cpu_pct > 0.0 {
                cpu += p.cpu_pct;
            }
            if let Some(kids) = self.children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
        out.cpu_pct = self.cpu_ready.then_some(cpu);
        Some(out)
    }
}

/// Amostrador dos processos da máquina, com estado para a CPU.
///
/// Como o [`ResourceCollector`](crate::ResourceCollector), não é `Sync`: quem
/// o compartilha o põe atrás de um `Mutex`, e [`sample`](Self::sample) lê o
/// `/proc` inteiro (no Linux); num runtime assíncrono, chame-o em
/// `spawn_blocking`.
#[cfg(feature = "collect")]
pub struct ProcessSampler {
    /// `None` se o `sysinfo` não tem suporte à plataforma.
    system: Option<System>,
    sampled_at: Instant,
    /// Já há duas amostras com intervalo suficiente.
    cpu_ready: bool,
    last: ProcessTable,
}

#[cfg(feature = "collect")]
impl Default for ProcessSampler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "collect")]
impl ProcessSampler {
    /// Já tira a primeira amostra: a CPU vale a partir da primeira chamada
    /// feita depois do intervalo mínimo.
    pub fn new() -> Self {
        let mut system = System::new().ok();
        if let Some(s) = system.as_mut() {
            refresh(s);
        }
        let mut sampler = Self {
            system,
            sampled_at: Instant::now(),
            cpu_ready: false,
            last: ProcessTable::default(),
        };
        sampler.last = sampler.table();
        sampler
    }

    /// Os processos agora. Chamadas mais próximas que o intervalo mínimo de
    /// CPU devolvem a amostra anterior (CPU de uma janela curta demais é
    /// ruído).
    pub fn sample(&mut self) -> ProcessTable {
        if self.sampled_at.elapsed() < crate::cpu_interval() {
            return self.last.clone();
        }
        let Some(system) = self.system.as_mut() else {
            return ProcessTable::default();
        };
        refresh(system);
        self.sampled_at = Instant::now();
        self.cpu_ready = true;
        self.last = self.table();
        self.last.clone()
    }

    fn table(&self) -> ProcessTable {
        let Some(system) = self.system.as_ref() else {
            return ProcessTable::default();
        };
        let samples = system
            .processes()
            .values()
            // Threads (Linux) repetiriam a memória do processo.
            .filter(|p| p.thread_kind() != Some(ThreadKind::Userland))
            .map(|p| ProcSample {
                pid: p.pid().as_u32(),
                parent: p.parent().map(|pp| pp.as_u32()),
                cpu_pct: p.cpu_usage(),
                memory: p.memory(),
            });
        ProcessTable::new(samples, self.cpu_ready)
    }
}

#[cfg(feature = "collect")]
fn refresh(system: &mut System) {
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: Option<u32>, cpu: f32, mem: u64) -> ProcSample {
        ProcSample {
            pid,
            parent,
            cpu_pct: cpu,
            memory: mem,
        }
    }

    #[test]
    fn soma_a_arvore_com_netos_e_ignora_os_de_fora() {
        let t = ProcessTable::new(
            [
                p(1, None, 1.0, 1000),
                p(10, Some(1), 5.0, 100),  // raiz (o agente)
                p(11, Some(10), 20.0, 50), // filho (um build)
                p(12, Some(11), 30.0, 25), // neto
                p(13, Some(10), 0.0, 5),   // filho ocioso
                p(20, Some(1), 90.0, 999), // fora da árvore
            ],
            true,
        );
        let u = t.tree(10).unwrap();
        assert_eq!(u.processes, 4);
        assert_eq!(u.memory, 180);
        assert_eq!(u.cpu_pct, Some(55.0));
        // Uma subárvore.
        assert_eq!(t.tree(11).unwrap().processes, 2);
        // A raiz da máquina soma tudo.
        assert_eq!(t.tree(1).unwrap().processes, 6);
    }

    #[test]
    fn raiz_ausente_e_none() {
        let t = ProcessTable::new([p(1, None, 0.0, 1)], true);
        assert_eq!(t.tree(42), None);
    }

    #[test]
    fn sem_amostra_anterior_a_cpu_fica_ausente() {
        let t = ProcessTable::new([p(10, None, 3.0, 7), p(11, Some(10), 4.0, 8)], false);
        let u = t.tree(10).unwrap();
        assert_eq!((u.processes, u.memory, u.cpu_pct), (2, 15, None));
    }

    #[test]
    fn ciclo_e_auto_pai_nao_travam() {
        // pid reaproveitado: 10 → 11 → 10; e um processo pai de si mesmo.
        let t = ProcessTable::new(
            [
                p(10, Some(11), 1.0, 1),
                p(11, Some(10), 1.0, 1),
                p(12, Some(12), 1.0, 1),
            ],
            true,
        );
        assert_eq!(t.tree(10).unwrap().processes, 2);
        assert_eq!(t.tree(12).unwrap().processes, 1);
    }

    #[test]
    fn cpu_invalida_nao_entra_na_soma() {
        let t = ProcessTable::new(
            [
                p(10, None, f32::NAN, 1),
                p(11, Some(10), -1.0, 1),
                p(12, Some(10), 2.5, 1),
            ],
            true,
        );
        assert_eq!(t.tree(10).unwrap().cpu_pct, Some(2.5));
    }

    #[cfg(feature = "collect")]
    #[test]
    fn amostrador_ve_o_proprio_processo_e_os_filhos() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("sleep");
        let mut s = ProcessSampler::new();
        std::thread::sleep(crate::cpu_interval());
        let t = s.sample();
        let me = std::process::id();
        let u = t.tree(me).expect("o próprio processo está na amostra");
        let _ = child.kill();
        let _ = child.wait();
        assert!(u.processes >= 2, "{u:?}");
        assert!(u.memory > 0);
        assert!(u.cpu_pct.is_some());
        // Chamada logo em seguida devolve a mesma amostra.
        assert_eq!(s.sample().tree(me), Some(u));
    }
}
