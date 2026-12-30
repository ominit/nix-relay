use super::{Algorithm, Digest};

#[test]
fn every_form_of_a_hash_reads_back_the_same() {
    for algorithm in Algorithm::ALL {
        let digest = algorithm.digest(b"hello");
        for text in [
            digest.sri(),
            digest.base16(),
            digest.nix32(),
            digest.base64(),
            format!("{}:{}", algorithm.name(), digest.nix32()),
        ] {
            assert_eq!(Digest::parse(&text, Some(algorithm)).unwrap(), digest);
        }
    }
}

#[test]
fn a_hash_of_another_type_or_length_is_refused() {
    let sri = Algorithm::Sha1.digest(b"hello").sri();
    assert!(Digest::parse(&sri, Some(Algorithm::Sha256)).is_err());
    assert!(Digest::parse("abc", Some(Algorithm::Sha256)).is_err());
    assert!(Digest::parse("sha256-AAAA", None).is_err());
}
