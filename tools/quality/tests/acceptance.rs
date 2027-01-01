use crewmoor_quality::{config, coverage, driver, source};
use std::{fs, process::Command};

#[test]
fn crap_boundaries() {
    assert_eq!(coverage::enforce(10, 1.0).unwrap(), 10.0);
    assert!(coverage::enforce(10, 0.999).is_err());
    assert!(coverage::enforce(11, 1.0).is_err());
    assert_eq!(coverage::score(2, 0.0).unwrap(), 6.0);
    for cov in [-1.0, 1.1, f64::NAN, f64::INFINITY] {
        assert!(coverage::score(2, cov).is_err());
    }
    assert!(coverage::score(0, 1.0).is_err());
}
#[test]
fn unwrap_context() {
    let code = "fn f(x: Option<u8>) -> u8 { x.unwrap() }";
    assert!(source::analyze(code, false).is_err());
    assert!(source::analyze(code, true).is_ok());
    assert!(source::analyze(&format!("{code} #[cfg(test)] mod tests {{}}"), false).is_err());
    assert!(source::analyze(&format!("#[cfg(test)] mod tests {{ {code} }}"), false).is_ok());
    assert!(source::analyze("fn f(x: Option<u8>) -> u8 { Option::unwrap(x) }", false).is_err());
    assert!(source::analyze("fn f(x: Option<u8>) -> u8 { x.expect(\"value\") }", false).is_ok());
}
#[test]
fn suppression_in_tests_and_macros() {
    for attr in [
        "#[allow(clippy::all)]",
        "#[expect(clippy::all)]",
        "#[cfg_attr(test, allow(warnings))]",
    ] {
        assert!(source::analyze(&format!("{attr} fn f() {{}}"), true).is_err());
    }
    assert!(
        source::analyze(
            "macro_rules! m { () => { #[allow(clippy::all)] fn f() {} }; }",
            false
        )
        .is_err()
    );
    assert!(source::analyze("fn f() { println!(\"{}\", x.unwrap()); }", false).is_err());
    assert!(source::analyze("#[test] fn f() { let n = x.unwrap(); }", false).is_ok());
}
#[test]
fn complexity_models() {
    let rows = source::analyze(
        "fn f(x: bool) { if x && x {} while x {} let c = || { if x {} }; }",
        false,
    )
    .unwrap();
    assert_eq!(rows[0].cc, 5);
    let rows = source::analyze("fn f() { fn g() { if true {} } }", false).unwrap();
    assert_eq!((rows[0].cc, rows[1].cc), (1, 2));
    let rows = source::analyze(
        "fn f(x: Option<u8>) -> u8 { let Some(v) = x else { return 0; }; v }",
        false,
    )
    .unwrap();
    assert_eq!(rows[0].cc, 2);
    let rows = source::analyze(
        "fn f() { struct S; impl S { fn m(x: bool) { if x {} } } trait T { fn t(x: bool) { if x {} } } }",
        false,
    )
    .unwrap();
    assert_eq!((rows[0].cc, rows[1].cc, rows[2].cc), (1, 2, 2));
    assert!(source::analyze("fn f() { custom!(); }", false).unwrap()[0].unsupported);
    assert!(
        source::analyze("fn f() { assert!(if x {true} else {false}); }", false).unwrap()[0]
            .unsupported
    );
}
#[test]
fn configuration_negatives() {
    for text in [
        "[lints.clippy]\nall='allow'",
        "[build]\nrustflags=['-A', 'warnings']",
        "[build]\nrustflags=['--cap-lints=allow']",
        "[build]\nrustc-wrapper='unknown'",
        "[build]\nrustc-wrapper='/home/gem/.cargo/bin/unknown'",
        "[build]\nrustc-wrapper='/opt/sccache/bin/sccache-dist'",
        "[build]\nrustc='/home/gem/.cargo/bin/sccache'",
    ] {
        assert!(config::document(text).is_err());
    }
    for wrapper in [
        "sccache",
        "/home/gem/.cargo/bin/sccache",
        "kache",
        "/home/gem/.cargo/bin/kache",
    ] {
        let text = format!(
            "[build]\nrustc-wrapper='{wrapper}'\nrustflags=['-C', 'link-arg=-fuse-ld=mold']"
        );
        assert!(config::document(&text).is_ok(), "{wrapper}");
    }
    assert!(config::environment([("RUSTFLAGS".into(), "-A warnings".into())].into_iter()).is_err());
    for text in [
        "cargo clippy -- -A warnings",
        "continue-on-error: true",
        "cargo clippy || true",
        "exit 0",
    ] {
        assert!(config::workflow(text).is_err());
    }
    assert!(config::workflow("group: quality-${{ github.head_ref || github.ref }}").is_ok());
    assert!(config::workflow("unclosed ${{ github.ref || true").is_err());
}
#[test]
fn coverage_validation() {
    for text in ["{}", r#"{"type":"llvm.coverage.json.export","data":[]}"#] {
        assert!(coverage::parse(text).is_err());
    }
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("lib.rs");
    fs::write(&path, "fn f() {}\n").unwrap();
    let json = serde_json::json!({"type":"llvm.coverage.json.export", "data":[{"files":[{"filename":path,"segments":[[1,1,1,true,true,false],[1,5,0,true,false,false]]}]}]});
    let report = coverage::parse(&json.to_string()).unwrap();
    let functions = source::analyze("fn f() {}", false).unwrap();
    assert_eq!(coverage::check_file(&path, &functions, &report).unwrap(), 1);
    assert!(coverage::fraction(&Default::default(), &functions[0]).is_err());
    // Multi-line uncovered segment sweeps across intermediate lines; nested fn lines are excluded.
    let multi = temp.path().join("multi.rs");
    let code = "fn outer(x: bool) {\n    if x {\n        let _a = 1;\n        let _b = 2;\n    }\n    fn inner() {\n        let _c = 3;\n    }\n    inner();\n}\n";
    fs::write(&multi, code).unwrap();
    let segs = serde_json::json!({"type":"llvm.coverage.json.export","data":[{"files":[{"filename":multi,"segments":[
        [1,1,1,true,true,false],
        [2,10,0,true,true,false],
        [5,6,1,true,false,false],
        [6,5,1,true,true,false],
        [8,6,0,false,false,false],
        [9,5,1,true,true,false],
        [10,2,0,false,false,false]
    ]}]}]});
    let report = coverage::parse(&segs.to_string()).unwrap();
    let fns = source::analyze(code, false).unwrap();
    let outer_cov = coverage::fraction_excluding(
        report.get(&multi.canonicalize().unwrap()).unwrap(),
        &fns[0],
        &[(fns[1].start, fns[1].end)],
    )
    .unwrap();
    // Lines 1,2,5,9,10 covered; lines 3,4 uncovered; lines 6..=8 excluded (inner) -> 5/7.
    assert!((outer_cov - 5.0 / 7.0).abs() < 1e-6, "got {outer_cov}");

    // Blank lines and // or /* ... */ comment-only lines inside swept segments must not inflate coverage,
    // while string/char literals containing /* or quotes are never misread as block comments.
    let commented = temp.path().join("commented.rs");
    let commented_code = "fn c<'a>(x: bool) -> &'a str {\n    // comment 1\n\n    /* block /* nested */\n       comment */\n    let _q = (b'\"', '\\'', \"/*\\\"*/\");\n    if x {\n        let _u = 1;\n    }\n    \"ok\"\n}\n";
    fs::write(&commented, commented_code).unwrap();
    let commented_segs = serde_json::json!({"type":"llvm.coverage.json.export","data":[{"files":[{"filename":commented,"segments":[
        [1,1,1,true,true,false],
        [7,10,0,true,true,false],
        [9,6,1,true,false,false],
        [11,2,0,false,false,false]
    ]}]}]});
    let creport = coverage::parse(&commented_segs.to_string()).unwrap();
    let cfns = source::analyze(commented_code, false).unwrap();
    let ccov = coverage::fraction(
        creport.get(&commented.canonicalize().unwrap()).unwrap(),
        &cfns[0],
    )
    .unwrap();
    // Executable lines: 1,6,7,9,10,11 covered (6) and line 8 uncovered (1) -> 6/7 (lines 2..=5 excluded).
    assert!((ccov - 6.0 / 7.0).abs() < 1e-6, "got {ccov}");
}
#[test]
fn orchestration_propagates_failure() {
    let plan = driver::plan("Cargo.toml".as_ref(), "coverage.json".as_ref());
    assert!(plan[1].ends_with(&["--".into(), "-D".into(), "warnings".into()]));
    assert!(driver::execute(&plan, |_| Ok(String::new())).is_ok());
    assert!(driver::execute(&plan, |_| Err("failure".into())).is_err());
    assert!(driver::command(&["--version".into()]).is_ok());
    assert!(driver::command(&["crewmoor-nonexistent-command".into()]).is_err());
}
#[test]
fn cli_and_missing_project() {
    let binary = env!("CARGO_BIN_EXE_crewmoor-quality");
    assert!(
        Command::new(binary)
            .arg("--help")
            .status()
            .unwrap()
            .success()
    );
    assert!(
        !Command::new(binary)
            .arg("invalid")
            .status()
            .unwrap()
            .success()
    );
    let temp = tempfile::tempdir().unwrap();
    assert!(driver::check(&temp.path().join("Cargo.toml")).is_err());
    assert!(driver::business(temp.path()).is_ok());
}
#[test]
fn fixture_policy_and_inventory() {
    let manifest = driver::root().join("fixtures/quality/Cargo.toml");
    assert!(!driver::policy(&manifest).unwrap().is_empty());
    assert!(driver::cli(vec!["lint-policy".into(), manifest.display().to_string()]).is_ok());
    assert!(
        driver::cli(vec![
            "crap".into(),
            manifest.display().to_string(),
            "/missing/report".into()
        ])
        .is_err()
    );
    assert!(driver::cli(vec!["check".into(), "/missing/manifest".into()]).is_err());
}

#[test]
fn raw_identifiers_cannot_bypass_policy() {
    for text in [
        "fn f(x: Option<u8>) -> u8 { x.r#unwrap() }",
        "fn f(x: Option<u8>) -> u8 { Option::r#unwrap(x) }",
        "#![r#allow(clippy::all)] fn f() {}",
        "#[r#expect(clippy::all)] fn f() {}",
        "#[cfg_attr(test, r#allow(clippy::all))] fn f() {}",
        "fn f() { println!(\"{}\", x.r#unwrap()); }",
    ] {
        assert!(source::analyze(text, false).is_err());
    }
    assert!(source::analyze("#[test] fn f() { x.r#unwrap(); }", false).is_ok());
}
#[test]
fn external_test_module_requires_explicit_context() {
    let helper = "pub fn helper() -> u8 { \"1\".parse::<u8>().unwrap() }";
    assert!(source::analyze(helper, false).is_err());
    assert!(source::analyze(&format!("#![cfg(test)]\n{helper}"), false).is_ok());
}

#[test]
fn crap_command_consumes_report_and_rejects_failure() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    let manifest = dir.path().join("Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname='metric-case'\nversion='0.0.0'\nedition='2024'\n",
    )
    .unwrap();
    let path = dir.path().join("src/lib.rs");
    fs::write(&path, "pub fn f(x: bool) { if x {} if x {} }\n").unwrap();
    driver::command(&[
        "generate-lockfile".into(),
        "--manifest-path".into(),
        manifest.display().to_string(),
    ])
    .unwrap();
    let report = dir.path().join("coverage.json");
    let json = serde_json::json!({"type":"llvm.coverage.json.export","data":[{"files":[{"filename":path,"segments":[[1,1,1,true,true,false]]}]}]});
    fs::write(&report, json.to_string()).unwrap();
    assert!(driver::crap(&manifest, &report).is_ok());
    let json = serde_json::json!({"type":"llvm.coverage.json.export","data":[{"files":[{"filename":path,"segments":[[1,1,0,true,true,false]]}]}]});
    fs::write(&report, json.to_string()).unwrap();
    assert!(driver::crap(&manifest, &report).is_err());
}

#[test]
fn verify_checks_tool_before_fixture_and_propagates_errors() {
    let paths = std::cell::RefCell::new(Vec::new());
    driver::verify_with(|path| {
        paths.borrow_mut().push(path.to_path_buf());
        Ok(())
    })
    .unwrap();
    let count = if driver::root().join("Cargo.toml").is_file() {
        4
    } else {
        3
    };
    assert_eq!(paths.borrow().len(), count);
    assert!(paths.borrow()[0].ends_with("tools/quality/Cargo.toml"));
    assert!(paths.borrow()[1].ends_with("fixtures/quality/Cargo.toml"));
    assert!(paths.borrow()[2].ends_with("hooks/tool-rule-hook/Cargo.toml"));
    let hook_failure = driver::verify_with(|path| {
        if path.ends_with("hooks/tool-rule-hook/Cargo.toml") {
            Err("hook failed".into())
        } else {
            Ok(())
        }
    });
    assert!(hook_failure.is_err());
    let missing = tempfile::tempdir().unwrap();
    for directory in ["tools/quality", "fixtures/quality"] {
        fs::create_dir_all(missing.path().join(directory)).unwrap();
        fs::write(missing.path().join(directory).join("Cargo.toml"), "").unwrap();
    }
    let missing_error = driver::verify_in(missing.path(), |_| Ok(())).unwrap_err();
    assert!(
        missing_error
            .to_string()
            .contains("hooks/tool-rule-hook/Cargo.toml")
    );
    assert!(driver::verify_with(|_| Err("check failed".into())).is_err());
}

#[test]
fn custom_cargo_home_rejects_lint_override() {
    let temp = tempfile::tempdir().unwrap();
    assert!(config::custom_home(temp.path()).is_ok());
    fs::write(
        temp.path().join("config.toml"),
        "[build]\nrustflags=['--cap-lints=allow']",
    )
    .unwrap();
    assert!(config::custom_home(temp.path()).is_err());
}

#[test]
fn invalid_coverage_segments_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("lib.rs");
    fs::write(&path, "fn f() {}\n").unwrap();
    for segment in [
        serde_json::json!([0, 1, 1, true, true, false]),
        serde_json::json!([1, 1, -1, true, true, false]),
        serde_json::json!([1, 1, 1]),
    ] {
        let report = serde_json::json!({"type":"llvm.coverage.json.export","data":[{"files":[{"filename":path,"segments":[segment]}]}]});
        assert!(coverage::parse(&report.to_string()).is_err());
    }
}

#[test]
fn macro_inner_attributes_and_cargo_expect_are_rejected() {
    assert!(
        source::analyze(
            "macro_rules! m { () => { mod inner { #![r#allow(clippy::all)] } }; }",
            false
        )
        .is_err()
    );
    assert!(config::document("[lints.clippy]\nall='expect'").is_err());
}

#[test]
fn cargo_subprocess_inherits_the_explicit_isolated_target_directory() {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .expect("set an absolute per-checkout CARGO_TARGET_DIR for verification");
    let target = std::path::PathBuf::from(target);
    assert!(target.is_absolute());
    let output = gate_metadata_for_target();
    let actual = std::path::PathBuf::from(output["target_directory"].as_str().unwrap());
    assert_eq!(
        actual.canonicalize().unwrap(),
        target.canonicalize().unwrap()
    );
}
fn gate_metadata_for_target() -> serde_json::Value {
    serde_json::from_str(
        &driver::command(&[
            "metadata".into(),
            "--locked".into(),
            "--no-deps".into(),
            "--format-version=1".into(),
            "--manifest-path".into(),
            driver::root()
                .join("tools/quality/Cargo.toml")
                .display()
                .to_string(),
        ])
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn independent_hook_targets_and_tests_are_in_quality_inventory() {
    let files = driver::inventory(&driver::root().join("hooks/tool-rule-hook/Cargo.toml")).unwrap();
    assert!(
        files
            .keys()
            .any(|path| path.ends_with("hooks/tool-rule-hook/src/lib.rs"))
    );
    assert!(
        files
            .keys()
            .any(|path| path.ends_with("hooks/tool-rule-hook/src/main.rs"))
    );
    let includes_scanner = files
        .iter()
        .any(|(path, test)| path.ends_with("hooks/tool-rule-hook/tests/scanner.rs") && *test);
    assert!(includes_scanner);
    let includes_verifier = files.iter().any(|(path, test)| {
        path.ends_with("hooks/tool-rule-hook/tests/session_verifier.rs") && *test
    });
    assert!(includes_verifier);
}
