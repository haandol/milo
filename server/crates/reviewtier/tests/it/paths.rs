use domain::{is_ci_pipeline_path, is_test_path};

#[test]
fn tests_are_known_by_the_common_conventions_of_each_language() {
    for path in [
        "tests/app.test.ts",
        "src/app.spec.js",
        "pkg/handler_test.go",
        "app/test_models.py",
        "src/test/java/com/acme/OrderTest.java",
        "src/OrderServiceTests.cs",
        "app/src/test/kotlin/OrderTest.kt",
        "Tests/AppTests/OrderTests.swift",
        "Sources/App/OrderTests.swift",
        "src/order_test.cc",
        "src/OrderTest.cpp",
        "lib/OrderTest.kt",
        "src/OrderSpec.scala",
        "src/OrderSpec.groovy",
        "Classes/OrderSpec.m",
        "spec/order_spec.rb",
        "lib/order_spec.rb",
        "lib/order_test.exs",
        "lib/order_test.dart",
        "app/src/androidTest/java/com/acme/OrderTest.java",
        "src/integrationTest/java/OrderFlow.java",
        "src/main/java/com/acme/OrderIT.java",
        "orders/tests.py",
        "src/orders/tests.rs",
        "tests/test_orders.rb",
        "src/components/order.test.vue",
        "src/components/__snapshots__/Total.test.tsx.snap",
        "src/snapshots/orders__total.snap",
        "tests/__snapshots__/test_total.ambr",
        "Sources/App/__Snapshots__/OrderTests/testTotal.1.txt",
        "src/OrderTest.testTotal.approved.txt",
        "pkg/parser/testdata/order.golden",
    ] {
        assert!(is_test_path(path), "{path} is not a test");
    }
    for path in [
        "src/app.ts",
        "MILO.md",
        "AGENTS.md",
        "src/Testing.java",
        "src/latest.ts",
        "src/Latest.kt",
        "src/Contest.swift",
        "src/GIT.java",
        "docs/api-spec.yaml",
        "src/protest.go",
        "src/snapshot.ts",
        "docs/snapshots.md",
    ] {
        assert!(!is_test_path(path), "{path} is a test");
    }
}

#[test]
fn external_ci_pipelines_are_told_apart_from_build_and_test_runner_settings() {
    for path in [
        ".github/workflows/ci.yml",
        ".gitlab-ci.yml",
        ".circleci/config.yml",
        "buildspec.yml",
        "Jenkinsfile",
        "azure-pipelines.yml",
        "bitbucket-pipelines.yml",
        ".travis.yml",
    ] {
        assert!(is_ci_pipeline_path(path), "{path} is no CI pipeline");
    }
    for path in ["package.json", "Makefile", "vitest.config.ts", "scripts/check.sh"] {
        assert!(!is_ci_pipeline_path(path), "{path} is a CI pipeline");
    }
}
