use super::*;

fn reading(seconds: u64, machine: u64, pool: u64, start: Instant) -> Reading {
    Reading {
        at: start + Duration::from_secs(seconds),
        machine: Duration::from_secs(machine),
        pool: Duration::from_secs(pool),
    }
}

#[test]
fn only_work_outside_the_pool_counts_as_load() {
    let start = Instant::now();
    let before = reading(0, 100, 50, start);
    assert_eq!(
        reading(10, 180, 100, start).outside_since(&before),
        Some(3000)
    );
    assert_eq!(reading(10, 120, 90, start).outside_since(&before), Some(0));
    assert_eq!(reading(0, 120, 60, start).outside_since(&before), None);
}

#[test]
fn a_finished_build_gives_its_memory_back() {
    let ledger = Arc::new(Ledger::default());
    let memory = || ledger.memory.load(Ordering::Relaxed);
    let mut first = Tab::new(ledger.clone());
    let mut second = Tab::new(ledger.clone());
    first.memory(100);
    second.memory(30);
    first.memory(60);
    assert_eq!(memory(), 90);
    drop(first);
    assert_eq!(memory(), 30);
}
