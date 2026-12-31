use super::{CHUNK, Compressed, decompress};

async fn round_trip(data: &[u8]) -> (usize, Vec<u8>) {
    let mut compressed = Compressed::new(data);
    let (mut chunks, mut restored) = (0, Vec::new());
    while let Some(chunk) = compressed.next().await.unwrap() {
        chunks += 1;
        restored.extend(decompress(&chunk).unwrap());
    }
    (chunks, restored)
}

#[tokio::test]
async fn data_of_any_length_arrives_unchanged_and_in_order() {
    let data: Vec<u8> = (0..=250)
        .flat_map(|n| [n; 1009])
        .cycle()
        .take(3 * CHUNK + 5)
        .collect();
    for (length, chunks) in [(0, 0), (1, 1), (CHUNK, 1), (CHUNK + 1, 2), (data.len(), 4)] {
        let data = &data[..length];
        assert_eq!(round_trip(data).await, (chunks, data.to_vec()));
    }
}

#[test]
fn data_that_is_not_compressed_or_too_long_is_refused() {
    assert!(decompress(b"nix archive").is_err());
    let long = zstd::bulk::compress(&vec![0; CHUNK + 1], 1).unwrap();
    assert!(decompress(&long).is_err());
}
