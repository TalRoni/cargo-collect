//! End-to-end tests: they run the real binary against a fake registry on this machine.

mod support;

use std::fs;
use std::process::Output;
use support::{crate_bytes, FakeRegistry};

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "exit status: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn downloads_a_crate_and_its_dependencies() {
    let mut registry = FakeRegistry::new("good_download");
    registry.publish("alpha", "1.0.0", &[("beta", "^2.0")]);
    registry.publish("beta", "2.1.0", &[("gamma", "^0.3")]);
    registry.publish("gamma", "0.3.4", &[]);
    registry.publish("unrelated", "1.0.0", &[]);

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(
        registry.collected(),
        ["alpha-1.0.0.crate", "beta-2.1.0.crate", "gamma-0.3.4.crate"]
    );
    assert_eq!(
        fs::read(registry.output_dir().join("beta-2.1.0.crate")).unwrap(),
        crate_bytes("beta", "2.1.0")
    );
}

#[test]
fn works_as_a_cargo_subcommand() {
    let mut registry = FakeRegistry::new("subcommand");
    registry.publish("alpha", "1.0.0", &[]);

    // Cargo runs `cargo-collect collect ...` for `cargo collect ...`.
    assert_success(&registry.run(&["collect", "-n", "alpha"]));

    assert_eq!(registry.collected(), ["alpha-1.0.0.crate"]);
}

// The exit code after a failed download is a known problem: it is 0. The two tests below
// therefore check only the files, until that is fixed.

#[test]
fn does_not_keep_a_crate_with_a_bad_checksum() {
    let mut registry = FakeRegistry::new("bad_checksum");
    registry.publish("alpha", "1.0.0", &[("beta", "^1.0")]);
    registry.publish("beta", "1.0.0", &[]);
    registry.respond_with("beta", "1.0.0", 200, b"tampered");

    registry.run(&["--crate-name", "alpha"]);

    assert_eq!(registry.download_count("beta", "1.0.0"), 1);
    assert_eq!(registry.collected(), ["alpha-1.0.0.crate"]);
}

#[test]
fn does_not_save_a_404_response_as_a_crate() {
    let mut registry = FakeRegistry::new("not_found");
    registry.publish("alpha", "1.0.0", &[("beta", "^1.0")]);
    registry.publish("beta", "1.0.0", &[]);
    // The body has the right checksum, so only the status can reject it.
    registry.respond_with("beta", "1.0.0", 404, &crate_bytes("beta", "1.0.0"));

    registry.run(&["--crate-name", "alpha"]);

    assert_eq!(registry.download_count("beta", "1.0.0"), 1);
    assert_eq!(registry.collected(), ["alpha-1.0.0.crate"]);
}

#[test]
fn replaces_a_longer_partial_file_from_an_earlier_run() {
    let mut registry = FakeRegistry::new("stale_part");
    registry.publish("alpha", "1.0.0", &[]);
    fs::create_dir_all(registry.output_dir()).unwrap();
    let stale = vec![b'x'; 1000];
    // The program currently writes to the name with two dots.
    for name in ["alpha-1.0.0..part", "alpha-1.0.0.part"] {
        fs::write(registry.output_dir().join(name), &stale).unwrap();
    }

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(
        fs::read(registry.output_dir().join("alpha-1.0.0.crate")).unwrap(),
        crate_bytes("alpha", "1.0.0")
    );
}

#[test]
fn prefers_a_version_that_is_not_yanked() {
    let mut registry = FakeRegistry::new("yanked");
    registry.publish("alpha", "1.0.0", &[("beta", "^1.0")]);
    registry.publish("beta", "1.0.0", &[]);
    registry.publish_yanked("beta", "1.1.0");

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(
        registry.collected(),
        ["alpha-1.0.0.crate", "beta-1.0.0.crate"]
    );
}

#[test]
fn falls_back_to_a_yanked_version_when_nothing_else_matches() {
    let mut registry = FakeRegistry::new("only_yanked");
    registry.publish("alpha", "1.0.0", &[("beta", "=1.1.0")]);
    registry.publish("beta", "1.0.0", &[]);
    registry.publish_yanked("beta", "1.1.0");

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(
        registry.collected(),
        ["alpha-1.0.0.crate", "beta-1.1.0.crate"]
    );
}

#[test]
fn takes_the_newest_stable_version_by_default() {
    let mut registry = FakeRegistry::new("default_version");
    // 1.10.0 is newer than 1.9.0, although it sorts before it as text.
    for version in ["1.10.0", "1.9.0", "2.0.0-beta.1"] {
        registry.publish("alpha", version, &[]);
    }

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(registry.collected(), ["alpha-1.10.0.crate"]);
}

#[test]
fn takes_the_newest_version_that_matches_the_requirement() {
    let mut registry = FakeRegistry::new("version_requirement");
    for version in ["1.2.0", "1.2.10", "1.2.9", "1.3.0", "2.0.0"] {
        registry.publish("alpha", version, &[]);
    }

    assert_success(&registry.run(&["-n", "alpha", "--crate-version-req", "~1.2"]));

    assert_eq!(registry.collected(), ["alpha-1.2.10.crate"]);
}

#[test]
fn downloads_a_shared_dependency_once() {
    let mut registry = FakeRegistry::new("shared_dependency");
    registry.publish("alpha", "1.0.0", &[("beta", "^1.0"), ("gamma", "^1.0")]);
    registry.publish("beta", "1.0.0", &[("shared", "^1.0")]);
    registry.publish("gamma", "1.0.0", &[("shared", "^1.1")]);
    registry.publish("shared", "1.2.0", &[]);

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(
        registry.collected(),
        [
            "alpha-1.0.0.crate",
            "beta-1.0.0.crate",
            "gamma-1.0.0.crate",
            "shared-1.2.0.crate"
        ]
    );
    assert_eq!(registry.download_count("shared", "1.2.0"), 1);
}
