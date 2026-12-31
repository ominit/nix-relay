use super::*;

const LIMITS: Limits = Limits {
    least: 30,
    enough: 70,
};

#[test]
fn a_low_disk_is_freed_up_to_the_wanted_space() {
    assert_eq!(LIMITS.to_free(30, u64::MAX), None);
    assert_eq!(LIMITS.to_free(29, u64::MAX), Some(41));
}

#[test]
fn a_collection_that_freed_too_little_is_not_repeated_until_more_is_used() {
    let limits = Limits {
        least: 3000,
        enough: 7000,
    };
    assert_eq!(limits.to_free(1000, 1000), None);
    assert_eq!(limits.to_free(980, 1000), None);
    assert_eq!(limits.to_free(900, 1000), Some(6100));
}

#[test]
fn a_collection_in_another_process_is_noticed() {
    let lock = tempfile::NamedTempFile::new().unwrap();
    assert!(!is_running(lock.path()));
    lock.as_file().lock().unwrap();
    assert!(is_running(lock.path()));
    lock.as_file().unlock().unwrap();
    assert!(!is_running(lock.path()));
}
