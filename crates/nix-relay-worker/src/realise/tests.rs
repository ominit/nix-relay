use super::{Built, Duration, Usage};

const FETCH: Duration = Duration::from_millis(110);
const BUILD: Duration = Duration::from_millis(720);
const PUSH: Duration = Duration::from_millis(230);

#[test]
fn reads_cpu_seconds_and_keeps_measured_phase_times() {
    let built = Built::parse(
        br#"[{"drvPath":"resolved.drv","outputs":{"out":"result"},"startTime":42,"stopTime":42,"cpuUser":1.25,"cpuSystem":0.000001}]"#,
    ).unwrap();
    assert_eq!(
        *built.usage(FETCH, BUILD, PUSH).unwrap(),
        Usage {
            fetch: FETCH,
            build: BUILD,
            push: PUSH,
            output_size: None,
            cpu_user: Some(Duration::from_millis(1250)),
            cpu_system: Some(Duration::from_micros(1)),
            sampled: None,
        }
    );
}

#[test]
fn reports_build_time_without_cgroups() {
    let built =
        Built::parse(br#"[{"outputs":{"out":"result"},"startTime":42,"stopTime":43}]"#).unwrap();
    let usage = built.usage(FETCH, BUILD, Duration::ZERO).unwrap();
    assert_eq!(usage.build, BUILD);
    assert_eq!(usage.cpu_user, None);
    assert_eq!(usage.cpu_system, None);
}

#[test]
fn preserves_each_valid_cpu_time_independently() {
    let second = Some(Duration::from_secs(1));
    for (fields, user, system) in [
        (r#""cpuUser":1"#, second, None),
        (r#""cpuSystem":1"#, None, second),
        (r#""cpuUser":-1,"cpuSystem":1"#, None, second),
        (r#""cpuUser":1,"cpuSystem":1e400"#, second, None),
        (r#""cpuUser":1e30,"cpuSystem":1"#, None, second),
        (
            r#""cpuUser":"bad","cpuSystem":0"#,
            None,
            Some(Duration::ZERO),
        ),
    ] {
        let json =
            format!(r#"[{{"outputs":{{"out":"result"}},"startTime":42,"stopTime":43,{fields}}}]"#);
        let built = Built::parse(json.as_bytes()).unwrap();
        let usage = built.usage(FETCH, BUILD, PUSH).unwrap();
        assert_eq!(
            (usage.cpu_user, usage.cpu_system),
            (user, system),
            "{fields}"
        );
    }
}

#[test]
fn skips_usage_for_valid_or_substituted_outputs() {
    let built =
        Built::parse(br#"[{"drvPath":"resolved.drv","outputs":{"out":"result"}}]"#).unwrap();
    assert_eq!(built.usage(FETCH, BUILD, PUSH), None);
    assert_eq!(built.outputs.get("out").map(String::as_str), Some("result"));
}

#[test]
fn ignores_incomplete_or_invalid_build_times() {
    for fields in [
        r#""startTime":42"#,
        r#""stopTime":42"#,
        r#""startTime":0,"stopTime":0"#,
        r#""startTime":1e400,"stopTime":42"#,
    ] {
        let json = format!(r#"[{{"outputs":{{"out":"result"}},{fields}}}]"#);
        assert_eq!(
            Built::parse(json.as_bytes())
                .unwrap()
                .usage(FETCH, BUILD, PUSH),
            None,
            "{fields}"
        );
    }
}
