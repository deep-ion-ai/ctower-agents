//! Recursos da máquina onde o daemon roda (#377): SO, CPU, memória e disco
//! dos volumes que o Control Tower usa.
//!
//! Comum ao `ctowerd` e ao `cthubd`, para os dois lerem a máquina com o mesmo
//! código e devolverem o mesmo formato ([`MachineResources`]).
//!
//! A leitura vem do crate `sysinfo` (macOS, Linux e WSL). O uso de CPU exige
//! duas amostras com intervalo entre elas, por isso o [`ResourceCollector`]
//! guarda estado: cada chamada compara com a amostra anterior, sem dormir.
//!
//! A resolução dos papéis dos volumes ([`resolve_volumes`]) é pura e recebe
//! os pontos de montagem prontos; o coletor só junta o I/O em volta dela.
//!
//! Também aqui (#378): a soma da árvore de processos de uma sessão
//! ([`processes`]) e a medição do disco ocupado pelo Control Tower
//! ([`usage`]).

pub mod processes;
pub mod usage;

#[cfg(feature = "collect")]
pub use processes::ProcessSampler;
pub use processes::{ProcSample, ProcessTable, TreeUsage};
pub use usage::{CtUsage, UsagePaths};

use std::path::{Path, PathBuf};
#[cfg(feature = "collect")]
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
#[cfg(feature = "collect")]
use sysinfo::{DiskRefreshKind, Disks, System, MINIMUM_CPU_UPDATE_INTERVAL};

/// Retrato dos recursos da máquina.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MachineResources {
    /// Nome e versão do SO (`"Linux (Ubuntu 24.04)"`, `"macOS 15.1 Sequoia"`).
    pub os: String,
    /// Versão do kernel (`uname -r`; no macOS, a do Darwin).
    pub kernel: String,
    /// Arquitetura da CPU (`x86_64`, `arm64`).
    pub arch: String,
    pub hostname: String,
    /// Segundos desde o boot.
    pub uptime_secs: u64,
    /// Load average; `None` onde a plataforma não tem (Windows).
    pub load_avg: Option<LoadAvg>,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    /// Os volumes dos papéis pedidos, um por ponto de montagem.
    pub volumes: Vec<Volume>,
    /// A máquina vista é virtual (a VM do WSL): a memória e os discos são os
    /// da VM, não os do host. `None` = máquina sem essa ressalva.
    pub virtualized: Option<Virtualization>,
}

/// Retrato compacto que o ambiente envia ao hub (#379): a máquina e o uso
/// do disco pelo Control Tower, sem os processos das sessões. O hub guarda o
/// último por ambiente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResourcesSnapshot {
    pub machine: MachineResources,
    /// Última medição do disco ocupado pelo Control Tower; ausente antes da
    /// primeira (ou com a medição desligada).
    pub ct_usage: Option<CtUsage>,
    /// Quando o retrato foi montado (ms desde a época, relógio do
    /// ambiente): a idade do `ct_usage` é `collected_at - measured_at`.
    pub collected_at: i64,
}

/// Load average de 1, 5 e 15 minutos.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LoadAvg {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

/// CPU da máquina.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CpuInfo {
    /// Núcleos lógicos.
    pub cores: u32,
    /// Uso global em % (0 a 100) desde a amostra anterior do coletor; `None`
    /// enquanto ainda não há duas amostras com intervalo suficiente.
    pub usage_pct: Option<f32>,
}

/// Memória e swap, em bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MemoryInfo {
    pub total: u64,
    pub used: u64,
    /// Disponível para novos processos (inclui cache que pode ser liberado).
    pub available: u64,
    pub swap: SwapInfo,
}

/// Swap, em bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SwapInfo {
    pub total: u64,
    pub used: u64,
}

/// Um volume (ponto de montagem) com os papéis que ele cumpre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Volume {
    /// Ponto de montagem.
    pub mount: String,
    /// Tamanho total, em bytes.
    pub total: u64,
    /// Espaço livre para o usuário do daemon, em bytes.
    pub free: u64,
    /// Para que o Control Tower usa o volume; em ordem, sem repetição.
    pub roles: Vec<VolumeRole>,
}

/// Para que serve um volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum VolumeRole {
    /// Onde ficam as worktrees das sessões.
    Worktrees,
    /// A pasta de configuração e estado do Control Tower.
    Config,
    /// A pasta dos docs dos projetos.
    Docs,
    /// A pasta de dados do hub, com o `hub.db` (#379).
    Data,
    /// A raiz do sistema.
    Root,
}

/// Por que a memória e os discos vistos não são os da máquina física.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Virtualization {
    /// Linux dentro do WSL: memória e discos são os da VM.
    Wsl,
}

/// Espaço de um disco montado, como o SO informa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSpace {
    pub mount: PathBuf,
    pub total: u64,
    pub free: u64,
}

/// Resolve o ponto de montagem de cada papel e junta os papéis por volume.
///
/// `roles` traz o caminho de cada papel, já absoluto e canônico. O ponto de
/// montagem de um caminho é o mais longo de `disks` que é prefixo dele (por
/// componentes). `same_device` confirma que o caminho está mesmo naquele
/// disco. Se não está, vale o primeiro de `disks` no mesmo dispositivo do
/// caminho: no macOS, `/Users/…` fica no volume de dados (montado em
/// `/System/Volumes/Data` e visto pela raiz por um firmlink), não no volume
/// de sistema montado em `/`. Sem nenhum, o caminho está num sistema de
/// arquivos que não aparece em `disks` (NFS, tmpfs) e o papel fica de fora
/// em vez de ser atribuído ao volume errado.
///
/// Dois papéis no mesmo ponto de montagem viram um volume só. Os volumes saem
/// na ordem em que o primeiro papel de cada um aparece em `roles`; se `disks`
/// repete um ponto de montagem, vale o primeiro.
pub fn resolve_volumes(
    roles: &[(VolumeRole, PathBuf)],
    disks: &[DiskSpace],
    same_device: impl Fn(&Path, &Path) -> bool,
) -> Vec<Volume> {
    let mut volumes: Vec<Volume> = Vec::new();
    for (role, path) in roles {
        let Some(by_prefix) = disks
            .iter()
            .filter(|d| path.starts_with(&d.mount))
            // `max_by_key` fica com o último empate; o primeiro deve vencer.
            .rev()
            .max_by_key(|d| d.mount.components().count())
        else {
            continue;
        };
        let disk = if same_device(path, &by_prefix.mount) {
            by_prefix
        } else if let Some(d) = disks.iter().find(|d| same_device(path, &d.mount)) {
            d
        } else {
            continue;
        };
        let mount = disk.mount.to_string_lossy().into_owned();
        match volumes.iter_mut().find(|v| v.mount == mount) {
            Some(v) => {
                if !v.roles.contains(role) {
                    v.roles.push(*role);
                    v.roles.sort();
                }
            }
            None => volumes.push(Volume {
                mount,
                total: disk.total,
                free: disk.free,
                roles: vec![*role],
            }),
        }
    }
    volumes
}

/// A virtualização vista pelo kernel: o do WSL tem `microsoft` na versão
/// (`5.15.167.4-microsoft-standard-WSL2`).
pub fn virtualization_from_kernel(kernel: &str) -> Option<Virtualization> {
    kernel
        .to_ascii_lowercase()
        .contains("microsoft")
        .then_some(Virtualization::Wsl)
}

/// Coletor com estado dos recursos da máquina.
///
/// Guarda a amostra anterior da CPU para calcular o uso sem bloquear cada
/// chamada. Não é `Sync` por design: quem o compartilha entre tarefas o põe
/// atrás de um `Mutex`. [`collect`](Self::collect) faz I/O de arquivo e
/// `statvfs` dos discos; num runtime assíncrono, chame-o em `spawn_blocking`.
#[cfg(feature = "collect")]
pub struct ResourceCollector {
    /// `None` se o `sysinfo` não tem suporte à plataforma: CPU e memória
    /// saem zeradas em vez de derrubar o daemon.
    system: Option<System>,
    disks: Option<Disks>,
    roles: Vec<(VolumeRole, PathBuf)>,
    /// Quando a amostra de CPU atual foi tirada.
    cpu_sampled_at: Instant,
    /// Uso calculado na última amostra válida.
    cpu_usage: Option<f32>,
}

#[cfg(feature = "collect")]
impl ResourceCollector {
    /// Coletor dos papéis dados. A raiz do sistema entra como
    /// [`VolumeRole::Root`] se não vier em `roles`.
    ///
    /// Já tira a primeira amostra de CPU, então o uso aparece a partir da
    /// primeira chamada feita depois de [`MINIMUM_CPU_UPDATE_INTERVAL`].
    pub fn new(roles: Vec<(VolumeRole, PathBuf)>) -> Self {
        let mut roles = roles;
        if !roles.iter().any(|(r, _)| *r == VolumeRole::Root) {
            roles.push((VolumeRole::Root, root_dir()));
        }
        let mut system = System::new().ok();
        if let Some(s) = system.as_mut() {
            s.refresh_cpu_usage();
        }
        Self {
            system,
            disks: Disks::new().ok(),
            roles,
            cpu_sampled_at: Instant::now(),
            cpu_usage: None,
        }
    }

    /// Os papéis com os caminhos configurados.
    pub fn roles(&self) -> &[(VolumeRole, PathBuf)] {
        &self.roles
    }

    /// Lê os recursos agora.
    pub fn collect(&mut self) -> MachineResources {
        self.sample_cpu();
        let (cores, memory) = match self.system.as_mut() {
            Some(s) => {
                s.refresh_memory();
                (s.cpus().len(), memory_info(s))
            }
            None => (0, MemoryInfo::default()),
        };

        let kernel = System::kernel_version().unwrap_or_default();
        let virtualized = if cfg!(target_os = "linux") {
            virtualization_from_kernel(&kernel)
        } else {
            None
        };
        let os = System::long_os_version()
            .or_else(|_| System::name())
            .unwrap_or_default();

        MachineResources {
            os,
            kernel,
            arch: System::cpu_arch(),
            hostname: System::host_name().unwrap_or_default(),
            uptime_secs: System::uptime().unwrap_or_default(),
            load_avg: load_avg(),
            cpu: CpuInfo {
                cores: u32::try_from(cores).unwrap_or(u32::MAX),
                usage_pct: self.cpu_usage,
            },
            memory,
            volumes: self.volumes(),
            virtualized,
        }
    }

    /// Nova amostra de CPU só se a anterior já tem o intervalo mínimo; senão
    /// fica o último uso calculado (chamadas seguidas dariam ruído).
    fn sample_cpu(&mut self) {
        let Some(system) = self.system.as_mut() else {
            return;
        };
        if self.cpu_sampled_at.elapsed() < cpu_interval() {
            return;
        }
        system.refresh_cpu_usage();
        self.cpu_sampled_at = Instant::now();
        let usage = system.global_cpu_usage();
        self.cpu_usage = usage.is_finite().then(|| usage.clamp(0.0, 100.0));
    }

    fn volumes(&mut self) -> Vec<Volume> {
        let Some(disks) = self.disks.as_mut() else {
            return Vec::new();
        };
        // A lista de montagens pode mudar; só o espaço, sem as estatísticas
        // de I/O.
        disks.refresh_specifics(true, DiskRefreshKind::nothing().with_storage());
        let spaces: Vec<DiskSpace> = disks
            .iter()
            .map(|d| DiskSpace {
                mount: d.mount_point().to_path_buf(),
                total: d.total_space(),
                free: d.available_space(),
            })
            .collect();
        let roles: Vec<(VolumeRole, PathBuf)> = self
            .roles
            .iter()
            .filter_map(|(r, p)| canonical_existing(p).map(|p| (*r, p)))
            .collect();
        resolve_volumes(&roles, &spaces, same_device)
    }
}

/// O intervalo mínimo entre amostras de CPU: o do `sysinfo`, com piso para
/// a média não sair de uma janela curta demais.
#[cfg(feature = "collect")]
pub(crate) fn cpu_interval() -> Duration {
    MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(200))
}

#[cfg(feature = "collect")]
fn memory_info(s: &System) -> MemoryInfo {
    MemoryInfo {
        total: s.total_memory(),
        used: s.used_memory(),
        available: s.available_memory(),
        swap: SwapInfo {
            total: s.total_swap(),
            used: s.used_swap(),
        },
    }
}

#[cfg(feature = "collect")]
fn load_avg() -> Option<LoadAvg> {
    if !cfg!(unix) {
        return None;
    }
    System::load_average().ok().map(|l| LoadAvg {
        one: l.one,
        five: l.five,
        fifteen: l.fifteen,
    })
}

#[cfg(feature = "collect")]
fn root_dir() -> PathBuf {
    PathBuf::from(std::path::MAIN_SEPARATOR_STR)
}

/// O caminho canônico do próprio caminho ou, se ele ainda não existe (a pasta
/// de worktrees antes da primeira sessão), do ancestral mais próximo que
/// existe: é nele que o caminho vai ser criado.
#[cfg(feature = "collect")]
fn canonical_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|p| p.canonicalize().ok())
}

#[cfg(all(unix, feature = "collect"))]
fn same_device(path: &Path, mount: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(path), std::fs::metadata(mount)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        // Sem como conferir: fica com a resolução pelo prefixo.
        _ => true,
    }
}

#[cfg(all(not(unix), feature = "collect"))]
fn same_device(_path: &Path, _mount: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests;
