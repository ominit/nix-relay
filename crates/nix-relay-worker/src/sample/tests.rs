use std::fs;

use tempfile::TempDir;

use super::*;

const DRV: &str = "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-thing.drv";
const HASH: &str = "0123456789abcdfghijklmnpqrsvwxyz";
const OTHER: &str = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";

struct Fake {
    dir: TempDir,
    watch: Watch,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let users = dir.path().join("users");
        fs::create_dir(&users).unwrap();
        let stat = dir.path().join("stat");
        let watch = Watch::new(&users, &stat, Arc::default(), DRV).unwrap();
        Self { dir, watch }
    }

    fn record(&self, uid: u32, hash: &str) -> PathBuf {
        let cgroup = self.dir.path().join(format!("nix-build@{hash}-{uid}"));
        fs::write(
            self.watch.cgroups.join(uid.to_string()),
            cgroup.to_str().unwrap(),
        )
        .unwrap();
        cgroup
    }

    fn build(&self, uid: u32, hash: &str, files: &[(&str, &str)]) -> PathBuf {
        let cgroup = self.record(uid, hash);
        fs::create_dir(&cgroup).unwrap();
        for (name, contents) in files {
            fs::write(cgroup.join(name), contents).unwrap();
        }
        cgroup
    }

    fn machine(&self, ticks: u64) {
        fs::write(
            &self.watch.stat,
            format!("cpu  {ticks} 0 0 0 0 0 0 0 0 0\n"),
        )
        .unwrap();
    }

    fn sample(&mut self) -> ControlFlow<()> {
        let now = self.watch.last + INTERVAL;
        self.watch.sample(|| now)
    }
}

fn pressure(some: u64) -> String {
    format!(
        "some avg10=1.50 avg60=0.30 avg300=0.06 total={some}\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=7\n"
    )
}

#[test]
fn reads_every_measurement_of_the_matching_build() {
    let mut fake = Fake::new();
    fake.build(30001, OTHER, &[("cpu.stat", "usage_usec 1\n")]);
    fake.build(
        30002,
        HASH,
        &[
            ("cpu.stat", "usage_usec 100000\nuser_usec 90000\n"),
            ("memory.stat", "anon 4000\nfile 900000\nshmem 96\n"),
            (
                "io.stat",
                "8:0 rbytes=10 wbytes=200 rios=1 wios=2 dbytes=5 dios=1\n8:16 rbytes=30 wbytes=400 rios=1 wios=2 dbytes=5 dios=1\n",
            ),
            ("cpu.pressure", &pressure(11)),
            ("memory.pressure", &pressure(12)),
            ("io.pressure", &pressure(13)),
        ],
    );
    assert!(fake.sample().is_continue());
    assert_eq!(
        fake.watch.sampled,
        Some(Sampled {
            peak_millicores: 2000,
            peak_memory: Some(4096),
            read: Some(40),
            written: Some(600),
            cpu_wait: Some(Duration::from_micros(11)),
            memory_wait: Some(Duration::from_micros(12)),
            io_wait: Some(Duration::from_micros(13)),
            slowed: None,
            others_percent: None,
        })
    );
}

#[test]
fn leaves_out_what_the_cgroup_does_not_have() {
    let mut fake = Fake::new();
    fake.build(
        30001,
        HASH,
        &[
            ("cpu.stat", "usage_usec 50000\n"),
            ("cpu.pressure", "garbage"),
        ],
    );
    assert!(fake.sample().is_continue());
    assert_eq!(
        fake.watch.sampled,
        Some(Sampled {
            peak_millicores: 1000,
            peak_memory: None,
            read: None,
            written: None,
            cpu_wait: None,
            memory_wait: None,
            io_wait: None,
            slowed: None,
            others_percent: None,
        })
    );
}

#[test]
fn keeps_looking_until_the_build_starts() {
    let mut fake = Fake::new();
    assert!(fake.sample().is_continue());
    fake.record(30001, HASH);
    assert!(fake.sample().is_continue());
    assert_eq!(fake.watch.sampled, None);
    let cgroup = fake.build(30002, HASH, &[("cpu.stat", "usage_usec 0\n")]);
    assert!(fake.sample().is_continue());
    assert_eq!(fake.watch.sampled, None);
    fs::write(cgroup.join("cpu.stat"), "usage_usec 50000\n").unwrap();
    assert!(fake.sample().is_continue());
    assert_eq!(fake.watch.sampled.unwrap().peak_millicores, 1000);
}

#[test]
fn ignores_a_build_that_someone_else_already_started() {
    let fake = Fake::new();
    let cgroup = fake.build(30001, HASH, &[("cpu.stat", "usage_usec 100000\n")]);
    let watch = || Watch::new(&fake.watch.cgroups, &fake.watch.stat, Arc::default(), DRV);
    assert!(watch().is_none());
    fs::remove_dir_all(cgroup).unwrap();
    assert!(watch().is_some());
}

#[test]
fn keeps_the_peak_and_the_last_totals_when_the_cgroup_goes_away() {
    let mut fake = Fake::new();
    let cgroup = fake.build(
        30001,
        HASH,
        &[
            ("cpu.stat", "usage_usec 100000\n"),
            ("cpu.pressure", &pressure(1)),
        ],
    );
    assert!(fake.sample().is_continue());
    fs::write(cgroup.join("cpu.stat"), "usage_usec 125000\n").unwrap();
    fs::write(cgroup.join("cpu.pressure"), pressure(2)).unwrap();
    assert!(fake.sample().is_continue());
    fs::write(cgroup.join("cpu.stat"), "").unwrap();
    fs::write(cgroup.join("cpu.pressure"), "").unwrap();
    assert!(fake.sample().is_break());
    let sampled = fake.watch.sampled.unwrap();
    assert_eq!(sampled.peak_millicores, 2000);
    assert_eq!(sampled.cpu_wait, Some(Duration::from_micros(2)));
}

fn beside(own: u64, machine_ticks: u64, waited: u64) -> Sampled {
    let mut fake = Fake::new();
    let cgroup = fake.build(
        30001,
        HASH,
        &[
            ("cpu.stat", "usage_usec 1\n"),
            ("cpu.pressure", &pressure(0)),
        ],
    );
    fake.machine(1000);
    assert!(fake.sample().is_continue());
    fake.machine(1000 + machine_ticks);
    fs::write(cgroup.join("cpu.stat"), format!("usage_usec {own}\n")).unwrap();
    fs::write(cgroup.join("cpu.pressure"), pressure(waited)).unwrap();
    assert!(fake.sample().is_continue());
    let end = fake.watch.last + Duration::from_secs(1);
    fake.watch.finish(end).unwrap()
}

#[test]
fn waiting_counts_as_slowed_only_for_the_part_others_used() {
    assert_eq!(beside(1_000_001, 100, 800_000).slowed, Some(Duration::ZERO));
    let shared = beside(1_000_001, 400, 800_000);
    assert_eq!(shared.slowed, Some(Duration::from_millis(600)));
    assert!(shared.others_percent.unwrap() > 0);
    assert_eq!(beside(1_000_001, 400, 0).slowed, Some(Duration::ZERO));
}

#[tokio::test]
async fn stops_when_the_build_is_dropped() {
    let Sampler { stop, task } = Sampler::start(DRV, Arc::default());
    drop(stop);
    let sampled = tokio::time::timeout(Duration::from_secs(10), task).await;
    assert_eq!(sampled.unwrap().unwrap(), None);
}
