use super::*;
use crate::generate::generate;

#[test]
fn the_scheduler_is_close_to_the_best_schedule_found() {
    let (mut knowing, mut learned) = (Vec::new(), Vec::new());
    for seed in 0..25 {
        let verdict = judge(&generate(seed, false), 60).unwrap();
        knowing.extend(verdict.lost(Fault::Algorithm));
        learned.extend(verdict.lost(Fault::Estimates));
    }
    let average = |lost: &[f64]| lost.iter().sum::<f64>() / lost.len() as f64;
    assert!(average(&knowing) < 0.05);
    assert!(average(&learned) < 0.08);
}
