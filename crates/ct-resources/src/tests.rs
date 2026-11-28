use super::*;

fn disk(mount: &str, total: u64, free: u64) -> DiskSpace {
    DiskSpace {
        mount: PathBuf::from(mount),
        total,
        free,
    }
}

fn role(r: VolumeRole, path: &str) -> (VolumeRole, PathBuf) {
    (r, PathBuf::from(path))
}

fn any_device(_: &Path, _: &Path) -> bool {
    true
}

#[test]
fn papel_cai_no_ponto_de_montagem_mais_longo() {
    let disks = [
        disk("/", 100, 40),
        disk("/srv", 500, 300),
        disk("/srv/dados", 900, 800),
    ];
    let roles = [
        role(VolumeRole::Worktrees, "/srv/dados/worktrees/acme-web"),
        role(VolumeRole::Docs, "/srv/docs"),
        role(VolumeRole::Root, "/"),
    ];
    let v = resolve_volumes(&roles, &disks, any_device);
    assert_eq!(
        v,
        vec![
            Volume {
                mount: "/srv/dados".into(),
                total: 900,
                free: 800,
                roles: vec![VolumeRole::Worktrees],
            },
            Volume {
                mount: "/srv".into(),
                total: 500,
                free: 300,
                roles: vec![VolumeRole::Docs],
            },
            Volume {
                mount: "/".into(),
                total: 100,
                free: 40,
                roles: vec![VolumeRole::Root],
            },
        ]
    );
}

#[test]
fn prefixo_e_por_componente_e_nao_por_texto() {
    // `/srvx` não está dentro de `/srv`.
    let disks = [disk("/", 100, 40), disk("/srv", 500, 300)];
    let roles = [role(VolumeRole::Config, "/srvx/ctower")];
    let v = resolve_volumes(&roles, &disks, any_device);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].mount, "/");
}

#[test]
fn papeis_no_mesmo_ponto_de_montagem_viram_um_volume() {
    let disks = [disk("/", 100, 40), disk("/home", 800, 200)];
    let roles = [
        role(VolumeRole::Worktrees, "/home/fulano/worktrees"),
        role(VolumeRole::Root, "/"),
        role(VolumeRole::Config, "/home/fulano/.config/ctower"),
        role(VolumeRole::Docs, "/home/fulano/docs"),
    ];
    let v = resolve_volumes(&roles, &disks, any_device);
    assert_eq!(
        v,
        vec![
            Volume {
                mount: "/home".into(),
                total: 800,
                free: 200,
                roles: vec![VolumeRole::Worktrees, VolumeRole::Config, VolumeRole::Docs],
            },
            Volume {
                mount: "/".into(),
                total: 100,
                free: 40,
                roles: vec![VolumeRole::Root],
            },
        ]
    );
}

#[test]
fn papeis_somados_saem_em_ordem_e_sem_repeticao() {
    let disks = [disk("/", 100, 40)];
    let roles = [
        role(VolumeRole::Root, "/"),
        role(VolumeRole::Docs, "/var/docs"),
        role(VolumeRole::Worktrees, "/var/wt"),
        role(VolumeRole::Docs, "/var/outros-docs"),
    ];
    let v = resolve_volumes(&roles, &disks, any_device);
    assert_eq!(v.len(), 1);
    assert_eq!(
        v[0].roles,
        vec![VolumeRole::Worktrees, VolumeRole::Docs, VolumeRole::Root]
    );
}

#[test]
fn ponto_de_montagem_repetido_vale_o_primeiro() {
    let disks = [disk("/", 100, 40), disk("/", 999, 999)];
    let roles = [role(VolumeRole::Root, "/")];
    let v = resolve_volumes(&roles, &disks, any_device);
    assert_eq!(v.len(), 1);
    assert_eq!((v[0].total, v[0].free), (100, 40));
}

#[test]
fn papel_sem_disco_fica_de_fora() {
    let disks = [disk("/srv", 500, 300)];
    let roles = [
        role(VolumeRole::Root, "/"),
        role(VolumeRole::Docs, "/srv/docs"),
    ];
    let v = resolve_volumes(&roles, &disks, any_device);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].roles, vec![VolumeRole::Docs]);
}

#[test]
fn papel_noutro_dispositivo_nao_cai_na_raiz() {
    // `/mnt/rede` é um NFS que não aparece na lista de discos: pelo prefixo
    // cairia em `/`, mas o dispositivo é outro.
    let disks = [disk("/", 100, 40)];
    let roles = [
        role(VolumeRole::Worktrees, "/mnt/rede/worktrees"),
        role(VolumeRole::Root, "/"),
    ];
    let v = resolve_volumes(&roles, &disks, |p, _| !p.starts_with("/mnt/rede"));
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].roles, vec![VolumeRole::Root]);
}

#[test]
fn papel_no_volume_de_dados_do_macos() {
    // No macOS, `/Users` é um firmlink para o volume de dados, montado em
    // `/System/Volumes/Data`: pelo prefixo cairia em `/` (o volume de
    // sistema), mas o dispositivo é o do volume de dados.
    let disks = [disk("/", 500, 400), disk("/System/Volumes/Data", 500, 100)];
    let roles = [
        role(VolumeRole::Worktrees, "/Users/fulano/worktrees"),
        role(VolumeRole::Root, "/"),
    ];
    let data_dev = |p: &Path| p.starts_with("/Users") || p.starts_with("/System/Volumes/Data");
    let v = resolve_volumes(&roles, &disks, |p, m| data_dev(p) == data_dev(m));
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].mount, "/System/Volumes/Data");
    assert_eq!(v[0].roles, vec![VolumeRole::Worktrees]);
    assert_eq!(v[1].mount, "/");
    assert_eq!(v[1].roles, vec![VolumeRole::Root]);
}

#[test]
fn sem_papeis_ou_sem_discos_nao_ha_volumes() {
    assert!(resolve_volumes(&[], &[disk("/", 1, 1)], any_device).is_empty());
    assert!(resolve_volumes(&[role(VolumeRole::Root, "/")], &[], any_device).is_empty());
}

#[test]
fn wsl_pela_versao_do_kernel() {
    assert_eq!(
        virtualization_from_kernel("5.15.167.4-microsoft-standard-WSL2"),
        Some(Virtualization::Wsl)
    );
    assert_eq!(
        virtualization_from_kernel("4.4.0-19041-Microsoft"),
        Some(Virtualization::Wsl)
    );
    assert_eq!(virtualization_from_kernel("6.8.0-51-generic"), None);
    assert_eq!(virtualization_from_kernel("24.1.0"), None);
}

#[test]
fn formato_json() {
    let r = MachineResources {
        os: "Linux (Exemplo 1.0)".into(),
        kernel: "6.8.0".into(),
        arch: "x86_64".into(),
        hostname: "maquina-exemplo".into(),
        uptime_secs: 3600,
        load_avg: Some(LoadAvg {
            one: 0.5,
            five: 0.25,
            fifteen: 0.125,
        }),
        cpu: CpuInfo {
            cores: 8,
            usage_pct: None,
        },
        memory: MemoryInfo {
            total: 16,
            used: 8,
            available: 6,
            swap: SwapInfo { total: 4, used: 1 },
        },
        volumes: vec![Volume {
            mount: "/".into(),
            total: 100,
            free: 40,
            roles: vec![VolumeRole::Worktrees, VolumeRole::Root],
        }],
        virtualized: Some(Virtualization::Wsl),
    };
    let j = serde_json::to_value(&r).unwrap();
    assert_eq!(
        j,
        serde_json::json!({
            "os": "Linux (Exemplo 1.0)",
            "kernel": "6.8.0",
            "arch": "x86_64",
            "hostname": "maquina-exemplo",
            "uptime_secs": 3600,
            "load_avg": {"one": 0.5, "five": 0.25, "fifteen": 0.125},
            "cpu": {"cores": 8, "usage_pct": null},
            "memory": {
                "total": 16, "used": 8, "available": 6,
                "swap": {"total": 4, "used": 1}
            },
            "volumes": [
                {"mount": "/", "total": 100, "free": 40, "roles": ["worktrees", "root"]}
            ],
            "virtualized": "wsl"
        })
    );
    let back: MachineResources = serde_json::from_value(j).unwrap();
    assert_eq!(back, r);
}

#[cfg(feature = "collect")]
#[test]
fn caminho_inexistente_usa_o_ancestral_que_existe() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("ainda/nao/existe");
    assert_eq!(
        canonical_existing(&missing),
        Some(dir.path().canonicalize().unwrap())
    );
}

/// Leitura real da máquina que roda o teste (Linux, WSL ou macOS).
#[cfg(feature = "collect")]
#[test]
fn coleta_real_preenche_a_maquina() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ResourceCollector::new(vec![(VolumeRole::Worktrees, dir.path().join("wt"))]);
    assert!(c.roles().iter().any(|(r, _)| *r == VolumeRole::Root));

    let r = c.collect();
    assert!(!r.os.is_empty());
    assert!(!r.arch.is_empty());
    assert!(r.cpu.cores > 0);
    assert!(r.memory.total > 0);
    assert!(r.memory.used <= r.memory.total);
    if cfg!(unix) {
        assert!(r.load_avg.is_some());
    }
    // A raiz sempre aparece; a pasta temporária pode estar num tmpfs que a
    // lista de discos não traz.
    assert!(
        r.volumes
            .iter()
            .any(|v| v.roles.contains(&VolumeRole::Root)),
        "{:?}",
        r.volumes
    );
    let mounts: Vec<&str> = r.volumes.iter().map(|v| v.mount.as_str()).collect();
    let mut dedup = mounts.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(mounts.len(), dedup.len());

    std::thread::sleep(cpu_interval());
    let r = c.collect();
    let usage = r.cpu.usage_pct.expect("uso de CPU na segunda amostra");
    assert!((0.0..=100.0).contains(&usage));
}

/// O papel da pasta de dados do hub (#379) e o retrato enviado ao hub.
#[test]
fn papel_data_e_retrato_em_json() {
    assert_eq!(
        serde_json::to_value(VolumeRole::Data).unwrap(),
        serde_json::json!("data")
    );
    let j = serde_json::json!({
        "machine": {
            "os": "", "kernel": "", "arch": "", "hostname": "", "uptime_secs": 0,
            "load_avg": null, "cpu": {"cores": 1, "usage_pct": null},
            "memory": {"total": 0, "used": 0, "available": 0, "swap": {"total": 0, "used": 0}},
            "volumes": [{"mount": "/", "total": 1, "free": 1, "roles": ["data", "root"]}],
            "virtualized": null
        },
        "ct_usage": null,
        "collected_at": 7
    });
    let r: ResourcesSnapshot = serde_json::from_value(j.clone()).unwrap();
    assert_eq!(r.collected_at, 7);
    assert_eq!(
        r.machine.volumes[0].roles,
        vec![VolumeRole::Data, VolumeRole::Root]
    );
    assert_eq!(serde_json::to_value(&r).unwrap(), j);
}
