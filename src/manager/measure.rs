//! Reproducible, opt-in measurement of the actual on-disk verification path.
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::Instant;

use super::*;
use crate::chunks::{
    MIB,
    Plan,
};
use crate::download::PartialFile;

#[test]
#[ignore = "writes 768 MiB across three disposable files"]
fn measure_verification() {
    let dir = tempfile::tempdir().unwrap();
    let total = 256 * MIB;
    let block = vec![42u8; MIB as usize];
    for size in [128, 64, 32] {
        let path = dir.path().join(format!("{size}.brook"));
        let identity = files::create(&path, true).unwrap();
        let mut f = OpenOptions::new().write(true).open(&path).unwrap();
        let plan = Plan::from_saved(total, size * MIB).unwrap();
        let mut p = PartialFile {
            path,
            identity,
            source: String::new(),
            etag: None,
            plan: Some(plan),
            saved: BTreeMap::new(),
            complete: false,
            copy_id: None,
            stream_hash: None,
            single_on_restart: false,
        };
        let now = Instant::now();
        for i in 0..plan.count() {
            let mut h = blake3::Hasher::new();
            for _ in 0..size {
                f.write_all(&block).unwrap();
                h.update(&block);
            }
            f.sync_data().unwrap();
            p.saved.insert(i, h.finalize().to_hex().to_string());
        }
        let write = now.elapsed();
        let (_, stop) = watch::channel(false);
        let mut times = Vec::new();
        for _ in 0..5 {
            let now = Instant::now();
            files::verify(&mut p, Some(total), &stop).unwrap();
            times.push(now.elapsed());
        }
        times.sort();
        p.saved.retain(|i, _| i % 2 == 0);
        let now = Instant::now();
        files::verify(&mut p, Some(total), &stop).unwrap();
        println!(
            "size={size} MiB writes+hash+sync={write:?} syncs={} full={:?} half={:?}",
            plan.count(),
            times[2],
            now.elapsed()
        );
    }
}
