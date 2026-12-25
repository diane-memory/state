//! What a changed file can do to work on other files. Code is held against code (`judge.rs`); of the rest
//! some never matters to code, some matters to all of it, and of the others State cannot tell.

use std::path::Path;

/// The languages whose functions and names State reads. A name of one says nothing in another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Js,
    Py,
    Rs,
    Go,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// texts, pictures, styles
    Harmless,
    Code(Family),
    /// it can change what any code does, or whether it builds: what it is, for the reader
    Everywhere(&'static str),
    /// data, a script, a language State does not read
    Unknown,
}

/// What a file is, by its name and its folder.
pub fn kind(path: &str) -> Kind {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or("");
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("");
    let folder = |f: &str| lower.starts_with(&format!("{f}/")) || lower.contains(&format!("/{f}/"));
    let begins = |all: &[&str]| all.iter().any(|b| name.starts_with(b));
    let ends = |all: &[&str]| all.iter().any(|b| name.ends_with(b));

    // which versions of others' code are used
    const LOCKS: &[&str] = &["package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb", "deno.lock", "cargo.lock", "poetry.lock", "uv.lock", "pdm.lock", "pipfile.lock", "gemfile.lock", "composer.lock", "go.sum", "go.work.sum", "flake.lock"];
    if LOCKS.contains(&name) || ends(&[".lock"]) {
        return Kind::Everywhere("a lock file");
    }
    const NEEDS: &[&str] = &["package.json", "cargo.toml", "pyproject.toml", "setup.py", "setup.cfg", "pipfile", "environment.yml", "environment.yaml", "go.mod", "go.work", "pnpm-workspace.yaml", "deno.json", "deno.jsonc", ".npmrc", ".python-version", ".nvmrc", ".node-version", "rust-toolchain", "rust-toolchain.toml", ".tool-versions", "gemfile", "composer.json", "manifest.in"];
    if NEEDS.contains(&name) || begins(&["requirements", "constraints"]) && matches!(ext, "txt" | "in") {
        return Kind::Everywhere("dependencies");
    }
    // how it is built and run
    const BUILD: &[&str] = &["makefile", "gnumakefile", "justfile", "cmakelists.txt", "dockerfile", "turbo.json", "nx.json", "lerna.json", "build.gradle", "build.gradle.kts", "settings.gradle", "pom.xml", "build", "build.bazel", "workspace", "meson.build", "tsconfig.json", "jsconfig.json", ".swcrc", ".babelrc", "babel.config.json", ".gitattributes", ".gitmodules"];
    if BUILD.contains(&name) || matches!(ext, "mk" | "cmake" | "gradle" | "bzl") || begins(&["tsconfig.", "vite.config.", "webpack.", "rollup.config.", "esbuild.", "babel.config.", "next.config.", "tsup.config.", "docker-compose", "gulpfile.", "dockerfile."]) || name == "build.rs" && !["src", "tests", "examples", "benches"].iter().any(|f| folder(f)) || matches!(name, "compose.yml" | "compose.yaml") || folder(".cargo") || folder(".github/workflows") {
        return Kind::Everywhere("the build");
    }
    // how it is tested and checked
    const TESTS: &[&str] = &["conftest.py", "pytest.ini", "tox.ini", "noxfile.py", ".coveragerc", "mypy.ini", ".mypy.ini", "ruff.toml", ".ruff.toml", ".flake8", ".pylintrc", "clippy.toml", ".clippy.toml", "rustfmt.toml", ".rustfmt.toml", "biome.json", "biome.jsonc", "pyrightconfig.json"];
    if TESTS.contains(&name) || begins(&["jest.config.", "jest.setup.", "vitest.config.", "vitest.setup.", "vitest.workspace.", "playwright.config.", "cypress.config.", "karma.conf.", ".mocharc", ".eslintrc", "eslint.config.", ".prettierrc", "prettier.config.", ".golangci."]) {
        return Kind::Everywhere("the test or lint configuration");
    }
    // what the data looks like, and what is written from it
    if folder("migrations") || folder("migration") || folder("alembic") || folder("migrate") {
        return Kind::Everywhere("a migration");
    }
    if matches!(ext, "proto" | "graphql" | "gql" | "prisma" | "avsc" | "thrift" | "capnp" | "fbs" | "xsd") || begins(&["schema.", "openapi.", "swagger."]) && !crate::analyze::is_code(name) {
        return Kind::Everywhere("a schema");
    }
    if folder("generated") || folder("__generated__") || folder("gen") || folder("vendor") || folder("node_modules") || name.contains(".generated.") || name.contains(".min.") || ends(&["_pb2.py", "_pb2.pyi", "_pb2_grpc.py", ".pb.go", "_gen.go", ".gen.go", ".gen.ts", ".g.ts", "_generated.go", "_generated.rs", "_generated.ts"]) {
        return Kind::Everywhere("generated code");
    }
    if name == ".env" || begins(&[".env.", "config.", "settings.", ".state"]) && matches!(ext, "env" | "json" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "local" | "example" | "test" | "production" | "development") {
        return Kind::Everywhere("the configuration");
    }

    match ext {
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => Kind::Code(Family::Js),
        "py" | "pyi" => Kind::Code(Family::Py),
        "rs" => Kind::Code(Family::Rs),
        "go" => Kind::Code(Family::Go),
        "md" | "mdx" | "rst" | "adoc" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "svg" | "avif" | "pdf" | "woff" | "woff2" | "ttf" | "otf" | "1" | "5" | "8" | "scd" | "css" | "scss" | "sass" | "less" | "drawio" => Kind::Harmless,
        "txt" if begins(&["readme", "changes", "changelog", "news", "authors", "contributors", "license", "notice", "todo", "history"]) || folder("docs") || folder("doc") => Kind::Harmless,
        _ if matches!(name, "readme" | "license" | "licence" | "copying" | "notice" | "authors" | "contributors" | "changelog" | "changes" | "news" | "todo" | "codeowners" | ".gitignore" | ".gitkeep" | ".dockerignore" | ".editorconfig" | ".mailmap" | ".gitblameignore" | ".git-blame-ignore-revs" | ".npmignore" | ".prettierignore") => Kind::Harmless,
        _ if begins(&["license", "copying"]) && ext != "json" || folder(".github/issue_template") || folder(".changeset") => Kind::Harmless,
        _ => Kind::Unknown,
    }
}

/// Whether a file is there for tests: nothing but tests uses what it has.
pub fn is_test(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or("");
    let folder = path.split('/').rev().skip(1).any(|f| matches!(f, "test" | "tests" | "testing" | "__tests__" | "spec"));
    folder || name.starts_with("test_") || ["_test.go", "_test.py", "_test.rs", "_tests.rs"].iter().any(|e| name.ends_with(e)) || name.contains(".test.") || name.contains(".spec.") || name == "tests.rs" || name == "conftest.py"
}

/// A lock file or a build file in the folder of an example matters to what is in that folder; None: to all.
pub fn to_whom(path: &str) -> Option<&str> {
    const APART: &[&str] = &["example", "examples", "demo", "demos", "docs", "doc", "e2e", "bench", "benches", "benchmarks", "playground", "playgrounds", "tutorials"];
    let folder = path.rsplit_once('/')?.0;
    folder.split('/').any(|f| APART.contains(&f)).then(|| &path[..folder.len() + 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_matters_to_everything_is_never_harmless() {
        for (path, what) in [
            ("web/package-lock.json", "a lock file"), ("Cargo.lock", "a lock file"), ("pyproject.toml", "dependencies"), ("requirements-dev.txt", "dependencies"), ("go.mod", "dependencies"),
            ("Makefile", "the build"), ("web/tsconfig.base.json", "the build"), ("crates/a/build.rs", "the build"), (".github/workflows/ci.yml", "the build"),
            ("tests/conftest.py", "the test or lint configuration"), ("vitest.config.ts", "the test or lint configuration"), ("tox.ini", "the test or lint configuration"),
            ("db/migrations/0007_add.sql", "a migration"), ("shop/migrations/0007_add.py", "a migration"), ("api/shop.proto", "a schema"), ("db/schema.sql", "a schema"),
            ("api/shop_pb2.py", "generated code"), ("web/src/generated/api.ts", "generated code"), (".env.test", "the configuration"), ("config.yaml", "the configuration"),
        ] {
            assert_eq!(kind(path), Kind::Everywhere(what), "{path}");
        }
        assert_eq!((to_whom("examples/shop/go.mod"), to_whom("api/go.mod"), to_whom("go.mod")), (Some("examples/shop/"), None, None));
        for path in ["README.md", "docs/api.rst", "LICENSE", "CHANGES.txt", "web/logo.svg", "web/app.css", ".gitignore"] {
            assert_eq!(kind(path), Kind::Harmless, "{path}");
        }
        for (path, family) in [("a/b.tsx", Family::Js), ("config.ts", Family::Js), ("src/compose.ts", Family::Js), ("src/cmd/build.rs", Family::Rs), ("tests/testsuite/build.rs", Family::Rs), ("shop/settings.py", Family::Py), ("src/schema/mod.rs", Family::Rs), ("a.go", Family::Go)] {
            assert_eq!(kind(path), Kind::Code(family), "{path}");
        }
        for path in ["tests/fixtures/orders.json", "run.sh", "Shop.java", "data.csv", "templates/page.html", "notes.txt"] {
            assert_eq!(kind(path), Kind::Unknown, "{path}");
        }
    }
}
