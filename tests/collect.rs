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

/// Checks that the run failed and returns what it wrote to stderr.
fn assert_failure(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    stderr
}

/// Checks that one line of `stderr` contains both the crate and the cause of its failure.
fn assert_reports(stderr: &str, crate_id: &str, cause: &str) {
    assert!(
        stderr
            .lines()
            .any(|line| line.contains(crate_id) && line.contains(cause)),
        "no line with {crate_id:?} and {cause:?} in: {stderr}"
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

#[test]
fn does_not_keep_a_crate_with_a_bad_checksum() {
    let mut registry = FakeRegistry::new("bad_checksum");
    registry.publish("alpha", "1.0.0", &[("beta", "^1.0")]);
    registry.publish("beta", "1.0.0", &[]);
    registry.respond_with("beta", "1.0.0", 200, b"tampered");

    let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert_reports(&stderr, "beta-1.0.0", "Mismatched Hash");
    assert_eq!(registry.output_files(".badsha256").len(), 1);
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

    let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert_reports(&stderr, "beta-1.0.0", "404");
    assert_eq!(registry.download_count("beta", "1.0.0"), 1);
    assert_eq!(registry.collected(), ["alpha-1.0.0.crate"]);
}

#[test]
fn writes_a_notfound_file_for_403_and_404() {
    for status in [403, 404] {
        let mut registry = FakeRegistry::new(&format!("notfound_file_{status}"));
        registry.publish("alpha", "1.0.0", &[]);
        registry.respond_with("alpha", "1.0.0", status, b"missing");

        let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

        assert_reports(
            &stderr,
            "alpha-1.0.0",
            &format!("Crate not found: {status}"),
        );
        assert_eq!(registry.output_files(".notfound").len(), 1);
    }
}

#[test]
fn reports_the_status_of_any_other_unsuccessful_response() {
    let mut registry = FakeRegistry::new("other_statuses");
    let failing = [("beta", 429), ("gamma", 500), ("delta", 206)];
    registry.publish(
        "alpha",
        "1.0.0",
        &[
            ("beta", "^1.0"),
            ("gamma", "^1.0"),
            ("delta", "^1.0"),
            ("epsilon", "^1.0"),
        ],
    );
    registry.publish("epsilon", "1.0.0", &[]);
    for (name, status) in failing {
        registry.publish(name, "1.0.0", &[]);
        // The body has the right checksum, so only the status can reject it.
        registry.respond_with(name, "1.0.0", status, &crate_bytes(name, "1.0.0"));
    }

    let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

    for (name, status) in failing {
        assert_reports(
            &stderr,
            &format!("{name}-1.0.0"),
            &format!("HTTP status {status}"),
        );
    }
    assert!(!stderr.contains("Mismatched Hash"), "stderr: {stderr}");
    assert!(registry.output_files(".badsha256").is_empty());
    assert_eq!(
        registry.collected(),
        ["alpha-1.0.0.crate", "epsilon-1.0.0.crate"]
    );
}

#[test]
fn does_not_report_an_error_body_as_a_bad_checksum() {
    let mut registry = FakeRegistry::new("error_body");
    registry.publish("alpha", "1.0.0", &[]);
    registry.respond_with("alpha", "1.0.0", 500, b"server error");

    let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert_reports(&stderr, "alpha-1.0.0", "HTTP status 500");
    assert!(!stderr.contains("Mismatched Hash"), "stderr: {stderr}");
    assert!(registry.output_files(".badsha256").is_empty());
}

#[test]
fn follows_a_redirect_to_the_crate_file() {
    let mut registry = FakeRegistry::new("redirect");
    registry.publish("alpha", "1.0.0", &[]);
    registry.respond_with("alpha", "1.0.0", 302, b"/mirror/1.0.0");
    registry.respond_with("mirror", "1.0.0", 200, &crate_bytes("alpha", "1.0.0"));

    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(registry.collected(), ["alpha-1.0.0.crate"]);
}

#[test]
fn reports_every_failed_crate_and_downloads_the_others() {
    let mut registry = FakeRegistry::new("several_failures");
    registry.publish(
        "alpha",
        "1.0.0",
        &[("beta", "^1.0"), ("gamma", "^2.0"), ("delta", "^3.0")],
    );
    registry.publish("beta", "1.0.0", &[]);
    registry.publish("gamma", "2.0.0", &[]);
    registry.publish("delta", "3.0.0", &[]);
    registry.respond_with("beta", "1.0.0", 404, b"missing");
    registry.respond_with("gamma", "2.0.0", 200, b"tampered");

    let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert_reports(&stderr, "beta-1.0.0", "404");
    assert_reports(&stderr, "gamma-2.0.0", "Mismatched Hash");
    for downloaded in ["alpha-1.0.0", "delta-3.0.0"] {
        assert!(!stderr.contains(downloaded), "stderr: {stderr}");
    }
    assert_eq!(
        registry.collected(),
        ["alpha-1.0.0.crate", "delta-3.0.0.crate"]
    );
}

#[test]
fn replaces_a_longer_partial_file_from_an_earlier_run() {
    let mut registry = FakeRegistry::new("stale_part");
    registry.publish("alpha", "1.0.0", &[]);
    fs::create_dir_all(registry.output_dir()).unwrap();
    let stale = vec![b'x'; 1000];
    // Earlier versions of the program wrote to the name with two dots.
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

/// A version whose pre-release and build parts contain dots, to check that names keep all of it.
const LONG_VERSION: &str = "1.0.0-beta.1+build.5";

/// Creates a registry with one crate, `alpha`, and leftovers of an earlier run with old names.
fn registry_with_old_leftovers(test_name: &str) -> FakeRegistry {
    let mut registry = FakeRegistry::new(test_name);
    registry.publish("alpha", LONG_VERSION, &[]);
    fs::create_dir_all(registry.output_dir()).unwrap();
    for name in ["part", "notfound", "badsha256"] {
        let old_name = format!("alpha-{LONG_VERSION}..{name}");
        fs::write(registry.output_dir().join(old_name), b"old").unwrap();
    }
    registry
}

#[test]
fn names_the_notfound_file_after_the_full_version_and_removes_the_part_file() {
    for status in [403, 404] {
        let registry = registry_with_old_leftovers(&format!("notfound_name_{status}"));
        registry.respond_with("alpha", LONG_VERSION, status, b"missing");

        assert_failure(&registry.run(&["--crate-name", "alpha"]));

        assert!(registry
            .output_files("")
            .contains(&format!("alpha-{LONG_VERSION}.notfound")));
        assert!(registry.output_files("part").is_empty());
    }
}

#[test]
fn names_the_badsha256_file_after_the_full_version_and_removes_the_part_file() {
    let registry = registry_with_old_leftovers("badsha256_name");
    registry.respond_with("alpha", LONG_VERSION, 200, b"tampered");

    assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert!(registry
        .output_files("")
        .contains(&format!("alpha-{LONG_VERSION}.badsha256")));
    assert!(registry.output_files("part").is_empty());
}

#[test]
fn leaves_no_file_after_another_unsuccessful_status() {
    let mut registry = FakeRegistry::new("no_part_after_500");
    registry.publish("alpha", "1.0.0", &[]);
    registry.respond_with("alpha", "1.0.0", 500, b"server error");

    assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert!(registry.output_files("").is_empty());
}

#[test]
fn leaves_no_file_after_an_interrupted_download() {
    let mut registry = FakeRegistry::new("interrupted");
    registry.publish("alpha", "1.0.0", &[]);
    registry.interrupt_download("alpha", "1.0.0");

    let stderr = assert_failure(&registry.run(&["--crate-name", "alpha"]));

    assert!(!stderr.contains("Mismatched Hash"), "stderr: {stderr}");
    assert_eq!(registry.download_count("alpha", "1.0.0"), 1);
    assert!(registry.output_files("").is_empty());
}

#[test]
fn a_successful_download_removes_the_leftovers_of_earlier_runs() {
    let registry = registry_with_old_leftovers("cleanup_after_success");
    let crate_file = format!("alpha-{LONG_VERSION}.crate");
    // Files of other versions and crates, which must stay.
    let mut expected = vec![crate_file];
    for name in ["alpha-1.0.0", "alpha-1.0.0-beta.1", "alpha-extra-1.0.0"] {
        for suffix in [".part", ".notfound", ".badsha256", "..notfound"] {
            let file = format!("{name}{suffix}");
            fs::write(registry.output_dir().join(&file), b"other").unwrap();
            expected.push(file);
        }
    }
    expected.sort();

    // Two failed runs leave both markers with the current names.
    registry.respond_with("alpha", LONG_VERSION, 404, b"missing");
    assert_failure(&registry.run(&["--crate-name", "alpha"]));
    registry.respond_with("alpha", LONG_VERSION, 200, b"tampered");
    assert_failure(&registry.run(&["--crate-name", "alpha"]));
    for marker in ["notfound", "badsha256"] {
        let file = format!("alpha-{LONG_VERSION}.{marker}");
        assert!(registry.output_files("").contains(&file), "no {file}");
    }

    registry.respond_with(
        "alpha",
        LONG_VERSION,
        200,
        &crate_bytes("alpha", LONG_VERSION),
    );
    assert_success(&registry.run(&["--crate-name", "alpha"]));

    assert_eq!(registry.output_files(""), expected);
}
