use super::*;

const FETCH: Duration = Duration::from_millis(110);
const BUILD: Duration = Duration::from_millis(720);
const PUSH: Duration = Duration::from_millis(230);
const SIZE: Option<u64> = Some(4096);

fn usage(times: &str) -> Option<Box<Usage>> {
    let json = format!(r#"[{{"drvPath":"a.drv","outputs":{{"out":"a"}}{times}}}]"#);
    let built = Built::parse(json.as_bytes()).unwrap();
    built.usage(FETCH, BUILD, PUSH, SIZE)
}

#[test]
fn a_build_reports_its_cpu_and_phase_times() {
    let times = r#","startTime":42,"stopTime":42,"cpuUser":1.25,"cpuSystem":0.000001"#;
    assert_eq!(
        *usage(times).unwrap(),
        Usage {
            fetch: FETCH,
            build: BUILD,
            push: PUSH,
            output_size: SIZE,
            cpu_user: Some(Duration::from_millis(1250)),
            cpu_system: Some(Duration::from_micros(1)),
            sampled: None,
        }
    );
}

#[test]
fn a_build_without_a_cgroup_reports_no_cpu_time() {
    let usage = usage(r#","startTime":42,"stopTime":43"#).unwrap();
    assert_eq!(usage.build, BUILD);
    assert_eq!((usage.cpu_user, usage.cpu_system), (None, None));
}

#[test]
fn nothing_is_reported_when_nothing_was_built() {
    assert_eq!(usage(""), None);
    assert_eq!(usage(r#","startTime":0,"stopTime":0"#), None);
}
