//! The supervisor on a fake cgroup tree in a temporary folder: no root.

use super::*;

const GIB: u64 = 1 << 30;

fn psi(avg10: f64) -> String {
    format!(
        "some avg10={avg10:.2} avg60=0.00 avg300=0.00 total=1\n\
         full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"
    )
}

/// Writes one cgroup's files as the kernel shows them.
fn cgroup(dir: &Path, memory: u64, cpu_usec: u64, io: u64, p: [f64; 3]) {
    std::fs::create_dir_all(dir).unwrap();
    let w = |f: &str, t: String| std::fs::write(dir.join(f), t).unwrap();
    w("memory.current", format!("{memory}\n"));
    w(
        "cpu.stat",
        format!("usage_usec {cpu_usec}\nuser_usec 1\nsystem_usec 1\n"),
    );
    w(
        "io.stat",
        format!("8:0 rbytes={io} wbytes={io} rios=1 wios=1 dbytes=0 dios=0\n"),
    );
    w("memory.pressure", psi(p[0]));
    w("cpu.pressure", psi(p[1]));
    w("io.pressure", psi(p[2]));
}

struct Tree(tempfile::TempDir);

impl Tree {
    fn new() -> Self {
        let t = Tree(tempfile::tempdir().unwrap());
        cgroup(t.0.path(), 0, 0, 0, [0.0; 3]);
        t
    }
    fn site(&self, name: &str, memory: u64, cpu_usec: u64, io: u64, p: [f64; 3]) {
        let dir = self
            .0
            .path()
            .join(format!("hammerwright-site@{name}.service"));
        cgroup(&dir, memory, cpu_usec, io, p);
    }
    fn stop(&self, name: &str) {
        std::fs::remove_dir_all(
            self.0
                .path()
                .join(format!("hammerwright-site@{name}.service")),
        )
        .unwrap();
    }
    fn read(&self) -> Snapshot {
        read(self.0.path())
    }
}

/// 4 GiB for the sites, 3 GiB ceiling: half protected, 1 GiB each for two.
fn sup() -> Supervisor {
    Supervisor::new(
        Settings::default(),
        Bounds {
            sites_memory: 4 * GIB,
            ceiling: 3 * GIB,
        },
    )
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

#[test]
fn reads_the_fake_tree_and_ignores_other_units() {
    let t = Tree::new();
    t.site("blog", 5 * MIB, 700, 30, [1.5, 2.25, 3.0]);
    cgroup(
        &t.0.path().join("hammerwright-pg@blog.service"),
        1,
        1,
        1,
        [99.0; 3],
    );
    std::fs::create_dir_all(t.0.path().join("hammerwright-site@gone.service")).unwrap();
    let s = t.read();
    assert_eq!(s.sites.len(), 1, "{s:?}");
    let r = &s.sites["blog"];
    assert_eq!((r.memory, r.cpu_usec, r.io_bytes), (5 * MIB, 700, 60));
    assert_eq!(r.pressure, [1.5, 2.25, 3.0]);
    assert!(has_psi(t.0.path()));
    // A slice not created yet: nothing, not an error.
    assert_eq!(read(&t.0.path().join("none")), Snapshot::default());
}

#[test]
fn host_file_keys_win_and_bad_ones_are_refused() {
    assert_eq!(settings_text("").unwrap(), Settings::default());
    let s = settings_text("[supervisor]\ncpu_weight = 200\nquiet_seconds = 60\n").unwrap();
    assert_eq!((s.cpu_weight, s.io_weight, s.quiet), (200, 100, secs(60)));
    for bad in [
        "protect_percent = 95",
        "io_weight = 4",
        "pressure_low = 20.0",
        "interval_seconds = 0",
        "quiet_seconds = 0",
        "something = 1",
    ] {
        assert!(
            settings_text(&format!("[supervisor]\n{bad}\n")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn every_site_gets_the_same_nominal_share_recomputed_as_sites_come_and_go() {
    let t = Tree::new();
    let mut s = sup();
    t.site("a", MIB, 0, 0, [0.0; 3]);
    let c = s.tick(&t.read(), secs(0));
    assert_eq!(c.len(), 1);
    assert_eq!(
        c[0].assignments(),
        [
            format!("MemoryLow={}", 2 * GIB),
            "MemoryHigh=infinity".into(),
            "CPUWeight=100".into(),
            "IOWeight=100".into()
        ]
    );
    assert_eq!(c[0].unit(), "hammerwright-site@a.service");
    assert_eq!(c[0].reason, Reason::Nominal { sites: 1 });
    // Nothing changes: nothing to do.
    assert!(s.tick(&t.read(), secs(2)).is_empty());
    t.site("b", MIB, 0, 0, [0.0; 3]);
    let c = s.tick(&t.read(), secs(4));
    let lows: Vec<_> = c.iter().map(|c| (c.site.as_str(), c.set[0])).collect();
    assert_eq!(
        lows,
        [
            ("a", (Property::MemoryLow, Some(GIB))),
            ("b", (Property::MemoryLow, Some(GIB)))
        ]
    );
    t.stop("b");
    let c = s.tick(&t.read(), secs(6));
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].set, [(Property::MemoryLow, Some(2 * GIB))]);
    // Protection is never more than the ceiling.
    let one = Supervisor::new(
        Settings {
            protect_percent: 90,
            ..Settings::default()
        },
        Bounds {
            sites_memory: 4 * GIB,
            ceiling: GIB,
        },
    );
    assert_eq!(one.nominal_low(1), GIB);
}

#[test]
fn memory_tightens_the_burster_in_steps_no_faster_than_psi_shows_and_not_below_nominal() {
    let t = Tree::new();
    let mut s = sup();
    t.site("big", 2900 * MIB, 0, 0, [40.0, 0.0, 0.0]);
    t.site("small", 100 * MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(0));
    // The neighbour feels it: the burster's memory.high comes down a step
    // (a quarter of ceiling minus nominal, 512 MiB) from what it uses.
    t.site("small", 100 * MIB, 0, 0, [25.0, 0.0, 0.0]);
    let c = s.tick(&t.read(), secs(2));
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].site, "big");
    assert_eq!(c[0].set, [(Property::MemoryHigh, Some(2388 * MIB))]);
    assert_eq!(
        c[0].reason,
        Reason::Tightened {
            resource: Resource::Memory,
            pressure: 25.0,
            neighbour: "small".into()
        }
    );
    // Not again before avg10 can show the step's effect.
    assert!(s.tick(&t.read(), secs(8)).is_empty());
    let mut highs = vec![];
    for i in 0..6 {
        for c in s.tick(&t.read(), secs(12 + i * 10)) {
            highs.push(c.set[0].1.unwrap() / MIB);
        }
    }
    // Down to the nominal share (1 GiB) and no further.
    assert_eq!(highs, [1876, 1364, 1024]);
    let st = s.state(secs(80), 1_000);
    assert_eq!(st.sites["big"].tightened, [Resource::Memory]);
    assert!(st.sites["small"].tightened.is_empty());
}

#[test]
fn hysteresis_loosens_only_after_a_quiet_period_up_to_the_ceiling() {
    let t = Tree::new();
    let mut s = sup();
    t.site("big", 2900 * MIB, 0, 0, [0.0; 3]);
    t.site("small", 100 * MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(0));
    t.site("small", 100 * MIB, 0, 0, [30.0, 0.0, 0.0]);
    assert_eq!(s.tick(&t.read(), secs(1)).len(), 1);
    // Between the thresholds: neither tighter (wait passed) nor looser.
    t.site("small", 100 * MIB, 0, 0, [5.0, 0.0, 0.0]);
    t.site("big", 100 * MIB, 0, 0, [0.0; 3]);
    for n in 2..100 {
        assert!(s.tick(&t.read(), secs(n)).is_empty(), "at {n}");
    }
    // Quiet from 100 s: one step at 130 s, the next 30 s after it.
    t.site("small", 100 * MIB, 0, 0, [1.0, 0.0, 0.0]);
    let mut steps = vec![];
    for n in 100..300 {
        for c in s.tick(&t.read(), secs(n)) {
            assert!(matches!(
                c.reason,
                Reason::Loosened {
                    resource: Resource::Memory,
                    ..
                }
            ));
            steps.push((n, c.set[0].1.map(|b| b / MIB)));
        }
        // A burst of pressure resets the quiet period.
        if n == 140 {
            t.site("small", 100 * MIB, 0, 0, [3.0, 0.0, 0.0]);
        } else if n == 141 {
            t.site("small", 100 * MIB, 0, 0, [1.0, 0.0, 0.0]);
        }
    }
    // 2388 -> 2900 -> 3412 is over the ceiling (3072): no memory.high at all.
    assert_eq!(steps, [(130, Some(2900)), (172, None)]);
    assert!(s.state(secs(300), 0).sites["big"].tightened.is_empty());
}

#[test]
fn weights_halve_to_an_eighth_and_come_back_to_nominal_never_above() {
    let t = Tree::new();
    let mut s = sup();
    t.site("busy", MIB, 0, 0, [0.0; 3]);
    t.site("calm", MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(0));
    let mut weights = vec![];
    for i in 1..=6u64 {
        // busy used 1 s of CPU, calm 10 ms; calm's CPU pressure is high.
        t.site("busy", MIB, i * 1_000_000, 0, [0.0; 3]);
        t.site("calm", MIB, i * 10_000, 0, [0.0, 50.0, 0.0]);
        for c in s.tick(&t.read(), secs(i * 10)) {
            assert_eq!(c.site, "busy");
            weights.push(c.set[0]);
        }
    }
    let w: Vec<_> = weights.iter().map(|(_, v)| v.unwrap()).collect();
    assert!(weights.iter().all(|(p, _)| *p == Property::CpuWeight));
    assert_eq!(w, [50, 25, 12]);
    t.site("calm", MIB, 70_000, 0, [0.0; 3]);
    let mut back = vec![];
    for n in 61..300 {
        back.extend(
            s.tick(&t.read(), secs(n))
                .into_iter()
                .map(|c| c.set[0].1.unwrap()),
        );
    }
    assert_eq!(back, [24, 48, 96, 100]);
}

#[test]
fn a_lone_site_or_an_even_load_is_never_tightened() {
    let t = Tree::new();
    let mut s = sup();
    t.site("only", 2900 * MIB, 0, 0, [90.0; 3]);
    s.tick(&t.read(), secs(0));
    for n in 1..60 {
        t.site("only", 2900 * MIB, n * 1_000_000, n * MIB, [90.0; 3]);
        assert!(s.tick(&t.read(), secs(n * 2)).is_empty());
    }
    // Two sites using the same: no burster.
    let t = Tree::new();
    let mut s = sup();
    t.site("a", 2000 * MIB, 0, 0, [50.0; 3]);
    t.site("b", 2000 * MIB, 0, 0, [50.0; 3]);
    s.tick(&t.read(), secs(0));
    assert!(s.tick(&t.read(), secs(20)).is_empty());
}

/// Host run 49226161630: the busy site burns every CPU and holds most of
/// the memory but does little I/O; the quiet one serves visitors. The
/// quiet site uses more I/O, and once the busy one is held back more CPU,
/// while the busy site feels pressure of its own doing.
#[test]
fn a_busy_sites_own_pressure_never_holds_back_its_quiet_neighbour() {
    let t = Tree::new();
    let mut s = sup();
    t.site("busy", 2500 * MIB, 0, 0, [0.0; 3]);
    t.site("calm", 100 * MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(0));
    let (mut busy_cpu, mut calm_cpu, mut calm_io) = (0, 0, 0);
    let mut seen = vec![];
    for i in 1..=30u64 {
        let held = s.sites["busy"].share.cpu_weight <= 12;
        // Held back to an eighth, the busy site gets less CPU than the
        // visitors' site (the journal's last line).
        busy_cpu += if held { 300_000 } else { 2_000_000 };
        calm_cpu += 500_000;
        calm_io += 50 * MIB;
        t.site("busy", 2500 * MIB, busy_cpu, 1024 * i, [30.0, 40.0, 30.0]);
        t.site("calm", 100 * MIB, calm_cpu, calm_io, [0.0, 30.0, 5.0]);
        for c in s.tick(&t.read(), secs(i * 10)) {
            if matches!(c.reason, Reason::Tightened { .. }) {
                seen.push((c.site.clone(), c.set[0]));
            }
        }
    }
    assert!(seen.iter().all(|(site, _)| site == "busy"), "{seen:?}");
    assert_eq!(
        seen.iter()
            .map(|(_, (_, v))| v.unwrap())
            .collect::<Vec<_>>(),
        [50, 25, 12],
        "{seen:?}"
    );
    let st = s.state(secs(300), 0);
    assert_eq!(st.sites["busy"].tightened, [Resource::Cpu]);
    assert!(st.sites["calm"].tightened.is_empty());
}

#[test]
fn the_state_file_round_trips_for_the_control_room() {
    let t = Tree::new();
    let mut s = sup();
    t.site("a", MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(5));
    let st = s.state(secs(15), 1_000);
    assert_eq!(st.sites["a"].since, 990);
    let path = t.0.path().join("state.json");
    write_state(&path, &st).unwrap();
    assert_eq!(read_state(&path), Some(st));
    assert_eq!(read_state(&t.0.path().join("none.json")), None);
}

#[test]
fn each_site_reads_its_level_published_in_its_own_folder_and_a_stale_one_is_nominal() {
    let t = Tree::new();
    let mut s = sup();
    t.site("busy", MIB, 0, 0, [0.0; 3]);
    t.site("calm", MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(0));
    let mut levels = vec![];
    for i in 1..=4u64 {
        t.site("busy", MIB, i * 1_000_000, 0, [0.0; 3]);
        t.site("calm", MIB, i * 10_000, 0, [0.0, 50.0, 0.0]);
        s.tick(&t.read(), secs(i * 10));
        let shares: BTreeMap<_, _> = s.shares(secs(i * 10), 1_000 + i).into_iter().collect();
        assert_eq!(shares["calm"].level, 0);
        assert!(shares["calm"].tightened.is_empty());
        levels.push(shares["busy"].level);
    }
    // Weight 50, 25, 12 (an eighth: the floor), then no further.
    assert_eq!(levels, [1, 2, 3, 3]);

    let out = t.0.path().join("published");
    let root = t.0.path().join("srv");
    std::fs::create_dir_all(root.join("later")).unwrap();
    std::fs::write(root.join("not-a-site"), "").unwrap();
    let shares = s.shares(secs(40), 1_040);
    publish_shares(&out, &root, &shares).unwrap();
    // A folder for a site not running yet, so its unit can bind it.
    assert!(out.join("later").is_dir());
    assert!(!out.join("not-a-site").exists());
    let busy = read_site_share(&out.join("busy").join(SHARE_FILE)).unwrap();
    assert_eq!(busy.level, 3);
    assert_eq!(busy.tightened, [Resource::Cpu]);
    assert_eq!(busy.level_at(1_040 + STALE_AFTER), 3);
    assert_eq!(
        busy.level_at(1_041 + STALE_AFTER),
        0,
        "the supervisor stopped"
    );
    assert_eq!(read_site_share(&out.join("later").join(SHARE_FILE)), None);

    // The balancer's view: held back as far as it goes for a quiet period.
    let summary = s.summary(&t.read(), secs(40), 1_040);
    let b = summary.sites.iter().find(|x| x.site == "busy").unwrap();
    assert_eq!(b.level, 3);
    assert!(!b.would_move, "not yet held for a quiet period");
    let later = s.summary(&t.read(), secs(40) + Settings::default().quiet, 1_100);
    assert!(later.sites.iter().any(|x| x.site == "busy" && x.would_move));
    assert!(
        later
            .sites
            .iter()
            .all(|x| x.site == "busy" || !x.would_move)
    );
    let mut local = Local;
    assert!(!local.wants_summary());
    local.report(&later);
}

#[test]
fn a_memory_step_is_a_level() {
    let t = Tree::new();
    let mut s = sup();
    t.site("busy", 2900 * MIB, 0, 0, [0.0; 3]);
    t.site("calm", 100 * MIB, 0, 0, [0.0; 3]);
    s.tick(&t.read(), secs(0));
    t.site("calm", 100 * MIB, 0, 0, [50.0, 0.0, 0.0]);
    s.tick(&t.read(), secs(10));
    let shares: BTreeMap<_, _> = s.shares(secs(10), 10).into_iter().collect();
    assert_eq!(shares["busy"].tightened, [Resource::Memory]);
    assert!(shares["busy"].level >= 1);
}

#[test]
fn a_failed_change_backs_off_doubling_up_to_a_minute_and_a_success_ends_it() {
    let s = Duration::from_secs;
    let mut b = Backoff::new(s(5));
    assert!(b.ready(s(0)) && !b.backing_off());
    assert_eq!(b.failed(s(10)), s(5));
    assert!(!b.ready(s(14)) && b.ready(s(15)));
    assert_eq!(b.failed(s(15)), s(10));
    assert_eq!(b.failed(s(25)), s(20));
    assert_eq!(b.failed(s(45)), s(40));
    assert_eq!(b.failed(s(85)), Backoff::MAX);
    assert_eq!(b.failed(s(145)), Backoff::MAX);
    assert!(!b.ready(s(204)) && b.ready(s(205)));
    b.succeeded();
    assert!(b.ready(s(205)) && !b.backing_off());
    assert_eq!(b.failed(s(300)), s(5));
}
