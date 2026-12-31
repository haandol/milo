use domain::*;

#[test]
fn a_test_is_known_by_its_directory_or_file_name() {
    let tests = [
        "test/a.js",
        "src/Tests/A.cs",
        "a/__tests__/b.ts",
        "e2e/login.ts",
        "app/src/androidTest/A.kt",
        "pkg/testdata/golden.json",
        "src/__snapshots__/a.snap",
        "a.test.ts",
        "a_test.go",
        "a.spec.rb",
        "a_spec.rb",
        "tests/test_a.py",
        "test_a.py",
        "app/tests.py",
        "src/tests.rs",
        "UserTest.java",
        "UserSpecs.cs",
        "UserIT.java",
        "a.approved.txt",
        "a.ambr",
        "guide.test.md",
    ];
    for path in tests {
        assert!(is_test_path(path), "{path}");
        assert!(!is_documentation_path(path), "{path}");
    }
    for path in ["src/a.ts", "src/latest/a.ts", "contest.py", "Testing.java", "AIT.java", "src/testing.rs", "test"]
    {
        assert!(!is_test_path(path), "{path}");
    }
}

#[test]
fn check_configuration_is_what_decides_which_checks_run() {
    for path in [
        ".github/workflows/ci.yml",
        "a/.gitlab/x",
        ".circleci/config.yml",
        ".gitlab-ci.yml",
        "Jenkinsfile.release",
        "buildspec-test.yaml",
        "azure-pipelines.yml",
        ".travis.yml",
        "bitbucket-pipelines.yml",
    ] {
        assert!(
            is_ci_pipeline_path(path) && is_check_configuration_path(path) && is_protected_path(path),
            "{path}"
        );
    }
    for path in [
        "Makefile",
        "web/package.json",
        "build.gradle.kts",
        "settings.gradle",
        "pom.xml",
        "pyproject.toml",
        "conftest.py",
        "Rakefile",
        ".mocharc.json",
        "vitest.workspace.ts",
        "tsconfig.build.json",
        "eslint.config.js",
        ".eslintrc",
    ] {
        assert!(!is_ci_pipeline_path(path), "{path}");
        assert!(is_check_configuration_path(path) && is_protected_path(path), "{path}");
    }
    for path in ["src/a.ts", "Makefile.am", "package.json.bak", "xgithub/a", "makefile"] {
        assert!(!is_check_configuration_path(path), "{path}");
    }
}

#[test]
fn authority_and_instructions_are_protected_whatever_the_case() {
    for path in [
        "AGENTS.md",
        "docs/agents.MD",
        "DESIGN.md",
        ".Milo/factory/MILO.md",
        "src/auth/login.ts",
        "src/Permissions/a.ts",
        "policies/a.json",
        "security",
        "docs/adr/0001.md",
    ] {
        assert!(is_protected_path(path), "{path}");
    }
    for path in ["src/author/a.ts", "src/authenticate.ts", "Docs/adr/0001.md", "README.md"] {
        assert!(!is_protected_path(path), "{path}");
    }
}

#[test]
fn prose_is_documentation() {
    for path in ["README.md", "docs/logo.svg", "a/Docs/b.html", "CHANGES.TXT", "guide.rst"] {
        assert!(is_documentation_path(path), "{path}");
    }
    for path in ["src/a.ts", "docs", "mydocs/a.html", "docs/tests/a.md"] {
        assert!(!is_documentation_path(path), "{path}");
    }
}

#[test]
fn credentials_and_keys_are_sensitive() {
    for path in [
        ".env",
        "app/.env.production",
        ".env.",
        "auth.json",
        "home/credentials",
        "credentials.json",
        ".ssh/id_rsa",
        "id_ed25519",
        "certs/server.pem",
        "a/b.key",
    ] {
        assert!(names_credentials(path) && is_sensitive_path(path), "{path:?}");
    }
    for path in [".environment", "id_rsa.pub", "keys.ts", "server.pem.txt", "a.key\n", ".ENV"] {
        assert!(!names_credentials(path) && !is_sensitive_path(path), "{path:?}");
    }
}

/// Git allows every character but NUL in a name, and none of them hides what the file is.
#[test]
fn a_line_terminator_in_a_name_hides_no_credentials() {
    for terminator in ['\n', '\r', '\u{2028}', '\u{2029}', '\u{85}'] {
        for path in [
            format!("a{terminator}b.key"),
            format!("certs/a{terminator}.pem"),
            format!("app/{terminator}b.pem"),
            format!(".env.a{terminator}b"),
            format!("a{terminator}b/auth.json"),
            format!("a{terminator}b/c.key"),
        ] {
            assert!(names_credentials(&path), "{path:?}");
        }
        assert!(!names_credentials(&format!("a.key{terminator}")), "another extension");
    }
}

#[test]
fn a_glob_matches_within_or_across_segments() {
    for (path, pattern) in [
        ("src/a.ts", "src/*.ts"),
        ("src/a/b/c.ts", "src/**"),
        ("src/", "src/**"),
        ("src/a/b/c.ts", "**/c.ts"),
        ("a.b+c(d)", "a.b+c(d)"),
        ("src/a/tests/b.ts", "src/**/tests/*.ts"),
        ("한글/문서.md", "한*/*.md"),
        ("a\nb", "a*b"),
        ("src/a", "src/***"),
        ("", ""),
        ("", "**"),
        ("aab", "*ab"),
    ] {
        assert!(matches_path(path, pattern), "{path:?} {pattern:?}");
    }
    for (path, pattern) in [
        ("src/a/b.ts", "src/*.ts"),
        ("src/a.ts", "src"),
        ("src", "src/**"),
        ("c.ts", "**/c.ts"),
        ("axb", "a.b"),
        ("a\nb", "a**b"),
        ("a\u{2028}b", "a**b"),
        ("a", ""),
        ("", "a"),
        ("ab", "a"),
        ("src/a/b", "src/a/b/*"),
    ] {
        assert!(!matches_path(path, pattern), "{path:?} {pattern:?}");
    }
}

/// A location is a glob that asks for more care, so a file whose name holds a line terminator is at it like any other.
#[test]
fn no_name_hides_a_file_from_its_location() {
    for (path, pattern, is_there) in [
        ("infra/a.tf", "infra/**", true),
        ("infra/a\u{2028}b.tf", "infra/**", true),
        ("infra/a\u{2029}/b\nc\rd.tf", "infra/**", true),
        ("a\u{2028}/b.sql", "**/*.sql", true),
        ("infra\u{2028}/a.tf", "infra/**", false),
        ("infra/a/b.tf", "infra/*", false),
    ] {
        assert_eq!(is_at_location(path, pattern), is_there, "{path:?} {pattern:?}");
    }
}

#[test]
fn a_glob_of_many_runs_is_matched_in_bounded_work() {
    let path = "a".repeat(2_000);
    for run in ["*a", "**a"] {
        assert!(matches_path(&path, &run.repeat(200)));
        assert!(!matches_path(&path, &format!("{}b", run.repeat(200))));
    }
}
