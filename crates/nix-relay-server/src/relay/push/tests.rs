use super::*;

const CACHE_HOST: WorkerId = 1;
const CLIENT: Holder = Holder::Client(7);
const PUSH: PushId = 3;
const UPLOAD: UploadId = 40;

fn paths() -> Vec<StorePath> {
    vec!["/nix/store/a".to_owned()]
}

fn started() -> Pushes {
    let mut pushes = Pushes::default();
    assert_eq!(
        pushes.start(
            CLIENT,
            PUSH,
            CACHE_HOST,
            Import {
                upload: UPLOAD,
                paths: paths(),
                realised: Vec::new(),
            }
        ),
        vec![Action::Worker(
            CACHE_HOST,
            RelayMessage::Import {
                upload: UPLOAD,
                paths: paths(),
                realised: Vec::new(),
            },
        )]
    );
    pushes
}

#[test]
fn a_push_runs_from_import_to_pushed() {
    let mut pushes = started();
    assert_eq!(pushes.active(CLIENT), Some((UPLOAD, CACHE_HOST)));
    assert_eq!(pushes.target(CLIENT, PUSH), Some((UPLOAD, CACHE_HOST)));
    assert_eq!(
        pushes.missing(CACHE_HOST, UPLOAD, paths()),
        vec![CLIENT.tell(Notice::Missing {
            push: PUSH,
            paths: paths(),
        })]
    );
    assert_eq!(
        pushes.done(CLIENT, PUSH),
        vec![Action::Worker(
            CACHE_HOST,
            RelayMessage::UploadDone { upload: UPLOAD },
        )]
    );
    assert_eq!(
        pushes.imported(CACHE_HOST, UPLOAD, None),
        vec![CLIENT.tell(Notice::Pushed {
            push: PUSH,
            error: None,
        })]
    );
    assert_eq!(pushes.active(CLIENT), None);
    assert!(pushes.done(CLIENT, PUSH).is_empty());
}

#[test]
fn only_the_cache_host_answers_for_a_push() {
    let mut pushes = started();
    assert!(pushes.missing(2, UPLOAD, paths()).is_empty());
    assert!(pushes.imported(2, UPLOAD, None).is_empty());
    assert_eq!(pushes.active(CLIENT), Some((UPLOAD, CACHE_HOST)));
}

#[test]
fn the_holder_leaving_ends_the_upload() {
    let mut pushes = started();
    assert_eq!(
        pushes.left(CLIENT),
        vec![Action::Worker(
            CACHE_HOST,
            RelayMessage::UploadDone { upload: UPLOAD },
        )]
    );
    assert_eq!(pushes.active(CLIENT), None);
}

#[test]
fn the_cache_host_leaving_fails_the_push() {
    let mut pushes = started();
    assert_eq!(
        pushes.left(Holder::Worker(CACHE_HOST)),
        vec![CLIENT.tell(Notice::Pushed {
            push: PUSH,
            error: Some("the cache host disconnected during the push".to_owned()),
        })]
    );
    assert_eq!(pushes.target(CLIENT, PUSH), None);
}
