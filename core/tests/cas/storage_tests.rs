use comline_core::package::build::cas::storage::{Hash, compress, decompress};

#[test]
fn test_hash_from_bytes() {
    let data = b"hello world";
    let hash = Hash::from_bytes(data);
    
    // Blake3 of "hello world" is deterministic
    let hex = hash.to_hex();
    assert_eq!(hex.len(), 64);
}

#[test]
fn test_hash_roundtrip() {
    let data = b"test data";
    let hash1 = Hash::from_bytes(data);
    let hex = hash1.to_hex();
    let hash2 = Hash::from_hex(&hex).unwrap();
    
    assert_eq!(hash1, hash2);
}

#[test]
fn what_is_no_hash_is_refused() {
    let hash = "ab".repeat(32);
    assert!(Hash::from_hex(&hash).is_ok());
    assert_eq!(Hash::from_hex(&hash.to_uppercase()).unwrap(), Hash::from_hex(&hash).unwrap());

    for text in [
        String::new(),
        hash[1..].to_string(),
        format!("{hash}ab"),
        hash.replacen("ab", "xy", 1),
        // A sign is no digit, though a number may start with one.
        hash.replacen("ab", "+a", 1),
        // As long as a hash, with a character of two bytes that two of its
        // pairs share.
        hash.replacen("abab", "a\u{e9}b", 1),
    ] {
        assert!(Hash::from_hex(&text).is_err(), "{text:?}");
    }
}

#[test]
fn test_hash_to_path() {
    let hash = Hash::from_hex("abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890").unwrap();
    let path = hash.to_path();
    
    // A filesystem path: compared as one, so it holds with `\\` on Windows.
    assert_eq!(path, std::path::Path::new("ab").join("cdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890"));
}

#[test]
fn test_compress_decompress() {
    let original = b"This is test data that should compress well. ".repeat(10);
    let compressed = compress(&original);
    let decompressed = decompress(&compressed).unwrap();
    
    assert_eq!(original.as_slice(), decompressed.as_slice());
    assert!(compressed.len() < original.len()); // Should be smaller
}

#[test]
fn test_hash_consistency() {
    let data = b"consistent data";
    let hash1 = Hash::from_bytes(data);
    let hash2 = Hash::from_bytes(data);
    
    assert_eq!(hash1, hash2);
    assert_eq!(hash1.to_hex(), hash2.to_hex());
}
