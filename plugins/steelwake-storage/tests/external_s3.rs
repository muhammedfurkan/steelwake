//! The adapter against an S3-compatible service *other than* `rclone serve s3`, started by the person running the test
//! (see `scripts/external-s3.sh`: several in Docker, or Amazon S3 and Cloudflare R2 with your own bucket). Opt-in: the test is `#[ignore]`d, so it shows up as
//! ignored (never as passed) unless run with `--ignored`, and then it **fails** when the variables are missing.
//!
//! Variables: `STEELWAKE_EXTERNAL_S3_ENDPOINT` (loopback `http://127.0.0.1:PORT`, an `https://` URL, or `aws` for Amazon S3), `STEELWAKE_EXTERNAL_S3_BUCKET` (must exist),
//! `STEELWAKE_EXTERNAL_S3_ACCESS_KEY`, `STEELWAKE_EXTERNAL_S3_SECRET_KEY`, optional `STEELWAKE_EXTERNAL_S3_REGION` and
//! `STEELWAKE_EXTERNAL_S3_LABEL` (printed in the report), `STEELWAKE_EXTERNAL_S3_PATH_STYLE` (`false`: bucket in the host name) and
//! `STEELWAKE_EXTERNAL_S3_EMULATOR` (set for a development emulator: a wrong secret that is accepted and an object that a refused
//! upload made unreadable are reported as differences instead of failing the run).

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use sha2::{Digest, Sha256};
use steelwake_storage::{Storage, StorageConfig, UploadOptions};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set to run this test"))
}

fn pattern(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect()
}

fn config(secret_override: Option<&str>) -> StorageConfig {
    let mut config = StorageConfig::new(
        var("STEELWAKE_EXTERNAL_S3_BUCKET"),
        var("STEELWAKE_EXTERNAL_S3_ACCESS_KEY"),
        secret_override.map_or_else(|| var("STEELWAKE_EXTERNAL_S3_SECRET_KEY"), str::to_owned),
    );
    let endpoint = var("STEELWAKE_EXTERNAL_S3_ENDPOINT");
    if endpoint != "aws" {
        config = config.with_endpoint(endpoint);
    }
    config.path_style =
        std::env::var("STEELWAKE_EXTERNAL_S3_PATH_STYLE").map_or(true, |v| v != "false");
    if let Ok(region) = std::env::var("STEELWAKE_EXTERNAL_S3_REGION") {
        config.region = region;
    }
    config.connect_timeout_ms = 5_000;
    config.request_timeout_ms = 120_000;
    config.max_retries = 1;
    config.retry_timeout_ms = 5_000;
    config
}

#[tokio::test]
#[ignore = "needs a running S3-compatible service: scripts/external-s3.sh"]
#[allow(
    clippy::too_many_lines,
    reason = "an ordered conformance run against one real S3-compatible service; the steps depend on each other and splitting would repeat the setup"
)]
async fn conformance_against_an_external_s3_service() {
    let label = std::env::var("STEELWAKE_EXTERNAL_S3_LABEL").unwrap_or_else(|_| "external".into());
    let store = Storage::connect(&config(None)).unwrap();
    let emulator = std::env::var_os("STEELWAKE_EXTERNAL_S3_EMULATOR").is_some();
    let mut findings: Vec<String> = Vec::new();
    let prefix = format!("conformance-{}", std::process::id());
    let key = |name: &str| format!("{prefix}/{name}");

    // Readiness and a small object.
    store.check().await.expect("readiness probe");
    let small = pattern(1_500);
    let info = store
        .put(
            &key("small.bin"),
            Bytes::from(small.clone()),
            UploadOptions::default().content_type("application/octet-stream"),
        )
        .await
        .unwrap();
    assert_eq!(info.size, small.len() as u64);
    assert_eq!(
        store.head(&key("small.bin")).await.unwrap().unwrap().size,
        small.len() as u64
    );
    assert_eq!(
        store
            .get(&key("small.bin"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        small.as_slice()
    );
    assert_eq!(
        store
            .get_range(&key("small.bin"), 100..200)
            .await
            .unwrap()
            .as_ref(),
        &small[100..200]
    );

    // Keys with spaces and non-ASCII text come back byte for byte.
    let odd = key("ünï cødé/ключ file (1).txt");
    store
        .put(&odd, Bytes::from_static(b"odd"), UploadOptions::default())
        .await
        .unwrap();
    assert_eq!(
        store
            .get(&odd)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"odd"
    );

    // Overwrite, delete, idempotent delete, absence.
    store
        .put(
            &key("small.bin"),
            Bytes::from_static(b"second"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get(&key("small.bin"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"second"
    );
    store.delete(&key("small.bin")).await.unwrap();
    store
        .delete(&key("small.bin"))
        .await
        .expect("deleting a missing key succeeds");
    assert!(store.head(&key("small.bin")).await.unwrap().is_none());
    let missing = store.get(&key("small.bin")).await.expect_err("missing key");
    assert_eq!(
        (missing.status().as_u16(), missing.code()),
        (404, "SWKST-002")
    );

    // Multipart streaming upload (20 MiB in 1 MiB chunks, above the 8 MiB single-request threshold) read back identically.
    let big = pattern(20 * 1024 * 1024);
    let chunks: Vec<Result<Bytes, std::io::Error>> = big
        .chunks(1024 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let uploaded = store
        .put_stream(
            &key("big.bin"),
            stream::iter(chunks),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(uploaded.size, big.len() as u64);
    let back = store
        .get(&key("big.bin"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        Sha256::digest(&back),
        Sha256::digest(&big),
        "multipart round trip"
    );

    // Credentials the service refuses surface as the documented 502, not as the service's text.
    let wrong = Storage::connect(&config(Some("definitely-not-the-secret"))).unwrap();
    match wrong.get(&key("big.bin")).await {
        Ok(_) if emulator => {
            findings.push(format!(
                "DIFFERENCE: {label} does not verify request signatures; a wrong secret was accepted"
            ));
        }
        Ok(_) => panic!("{label} accepted a wrong secret"),
        Err(denied) => assert_eq!(
            (denied.status().as_u16(), denied.code()),
            (502, "SWKST-003"),
            "{denied}"
        ),
    }

    // Signed download: works while valid, the URL redacts itself in Debug.
    let http = reqwest::Client::new();
    let signed = store
        .presign_get(&key("big.bin"), Duration::from_secs(60))
        .await
        .unwrap();
    assert!(!format!("{signed:?}").contains("X-Amz-Signature"));
    let fetched = http.get(signed.expose()).send().await.unwrap();
    assert_eq!(fetched.status().as_u16(), 200, "presigned GET");
    assert_eq!(fetched.bytes().await.unwrap().len(), big.len());

    // Signed upload bound to a content hash: the right content is accepted ...
    let body = pattern(4_096);
    let digest: [u8; 32] = Sha256::digest(&body).into();
    let put_url = store
        .presign_put(
            &key("signed.bin"),
            Duration::from_secs(60),
            &digest,
            Some("image/png"),
        )
        .await
        .unwrap();
    let mut request = http.put(put_url.expose()).body(body.clone());
    for (name, value) in &put_url.required_headers {
        request = request.header(name, value);
    }
    let accepted = request.send().await.unwrap();
    assert!(
        accepted.status().is_success(),
        "signed PUT with the right content answered {}",
        accepted.status()
    );
    assert_eq!(
        store
            .get(&key("signed.bin"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        body.as_slice()
    );

    // ... and what the service does with *different* content is the service's behaviour: reported, not assumed.
    let other = pattern(4_097);
    let mut request = http.put(put_url.expose()).body(other.clone());
    for (name, value) in &put_url.required_headers {
        request = request.header(name, value);
    }
    let status = request.send().await.unwrap().status();
    let stored = store.get(&key("signed.bin")).await.unwrap().bytes().await;
    match stored {
        Ok(stored) if status.is_success() && stored.as_ref() == other.as_slice() => {
            findings.push(format!(
                "DIFFERENCE: {label} accepted a signed upload whose body did not match the signed SHA-256 (status {status}); the checksum binding is not enforced by this service"
            ));
        }
        Ok(stored) => findings.push(format!(
            "{label} refused a signed upload with different content (status {status}); stored content unchanged: {}",
            stored.as_ref() == body.as_slice()
        )),
        Err(error) if emulator && !status.is_success() => findings.push(format!(
            "DIFFERENCE: {label} refused a signed upload with different content (status {status}) but the stored object can no longer be read ({error})"
        )),
        Err(error) => panic!("reading the object after the second upload (status {status}) failed: {error}"),
    }

    // Cleanup.
    for name in ["big.bin", "signed.bin"] {
        store.delete(&key(name)).await.unwrap();
    }
    store.delete(&odd).await.unwrap();
    eprintln!("== {label}: all asserted checks passed; findings:");
    for finding in &findings {
        eprintln!("   {finding}");
    }
}
