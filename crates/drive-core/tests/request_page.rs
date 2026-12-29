//! What the file request page seals must open here. The page is JavaScript with its own ML-KEM-1024
//! and SHA3, so this is also a check of one implementation against another.

use drive_core::{
    decode_b64, encode_b64, generate_pq_keypair, open_request_upload, request_key_fingerprint,
    CoreError, PqSecretKey,
};
use serde_json::{json, Value};
use uuid::Uuid;

const FILE_KEY: [u8; 32] = [7; 32];

fn payload() -> Value {
    json!({
        "file_key_b64": encode_b64(&FILE_KEY),
        "name": "Büro 写真.jpg",
        "size_bytes": 3_000_000,
        "mime_type": "image/jpeg",
        "chunk_count": 3
    })
}

fn assert_opens(secret: &PqSecretKey, request_id: Uuid, upload_id: Uuid, envelope: &[u8]) {
    let opened = open_request_upload(secret, request_id, upload_id, envelope).unwrap();
    assert_eq!(opened.file_key.as_bytes(), &FILE_KEY);
    assert_eq!(opened.name, "Büro 写真.jpg");
    assert_eq!(opened.size_bytes, 3_000_000);
    assert_eq!(opened.mime_type, "image/jpeg");
    assert_eq!(opened.chunk_count, 3);

    let other_upload = open_request_upload(secret, request_id, Uuid::new_v4(), envelope);
    assert!(matches!(other_upload, Err(CoreError::AuthenticationFailed)));
}

/// Envelopes recorded from the page's code: the current one, and the X25519-only one before it.
#[test]
fn recorded_page_envelopes_open() {
    let vectors: Value = serde_json::from_str(include_str!("request_page_vectors.json")).unwrap();
    let text = |name: &str| vectors[name].as_str().unwrap();
    let secret = PqSecretKey::from_bytes(&decode_b64(text("vault_secret_key_b64")).unwrap()).unwrap();
    let request_id = text("request_id").parse().unwrap();
    let upload_id = text("upload_id").parse().unwrap();
    assert_eq!(request_key_fingerprint(&secret.public_key()), text("fingerprint"));

    for (name, magic) in [("pq01_envelope_b64", b"PQ01"), ("fr01_envelope_b64", b"FR01")] {
        let envelope = decode_b64(text(name)).unwrap();
        assert!(envelope.starts_with(magic));
        assert_opens(&secret, request_id, upload_id, &envelope);

        for position in [4, envelope.len() / 2, envelope.len() - 1] {
            let mut damaged = envelope.clone();
            damaged[position] ^= 1;
            assert!(open_request_upload(&secret, request_id, upload_id, &damaged).is_err());
        }
        assert!(open_request_upload(&secret, request_id, upload_id, &envelope[..60]).is_err());
    }
}

#[test]
#[ignore = "needs Node"]
fn the_current_page_seals_for_a_new_vault() {
    let vault = generate_pq_keypair();
    let other = generate_pq_keypair();
    let (request_id, upload_id) = (Uuid::new_v4(), Uuid::new_v4());
    let public_key = vault.public.to_bytes();
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let fingerprint = request_key_fingerprint(&vault.public);
    let input = json!({
        "public_key_b64": encode_b64(&public_key),
        "request_id": request_id,
        "upload_id": upload_id,
        "payload": payload(),
        "fingerprints": [
            fingerprint,
            // Links from before file requests were post-quantum.
            hex(&public_key[1568..1584]),
            request_key_fingerprint(&other.public),
            hex(&other.public.to_bytes()[1568..1584]),
            // A shortened fingerprint would be easier to match with another key.
            &fingerprint[..32],
            &fingerprint[..2],
            ""
        ]
    });
    let out = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/seal_with_request_page.mjs"))
        .arg(input.to_string())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let sealed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(sealed["accepts"], json!([true, true, false, false, false, false, false]));
    let envelope = decode_b64(sealed["envelope_b64"].as_str().unwrap()).unwrap();
    assert!(envelope.starts_with(b"PQ01"));
    assert_opens(&vault.secret, request_id, upload_id, &envelope);
}
