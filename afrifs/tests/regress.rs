//! Replays every input a fuzz campaign crashed on, once fixed (`afrifs/tests/regress/<target>-<what>`), through the
//! same entry point the target calls. A panic here is the bug back.
use afrifs::fuzzing::*;
use std::fs;

#[test]
fn every_fixed_crash_input_replays_cleanly() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/regress");
    let mut n = 0;
    for entry in fs::read_dir(dir).expect("tests/regress") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let data = fs::read(&path).unwrap();
        match name.split('-').next().unwrap_or("") {
            "afrifs_image" => fuzz_image(&data),
            "afrifs_meta" => fuzz_meta(&data),
            "afrifs_walk" => fuzz_walk(&data),
            "afrifs_ops" => fuzz_ops(&data),
            other => panic!("{}: no target named {}", name, other),
        }
        println!("[afrifs regress] {} ok", name);
        n += 1;
    }
    assert!(n >= 1, "no regression inputs found");
}
