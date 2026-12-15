//! Built-in language server definitions.

use std::collections::BTreeMap;

use super::LspServerConfig;

/// Built-in table: ids only carry defaults; nothing is downloaded.
#[must_use]
pub fn builtin_servers() -> Vec<LspServerConfig> {
    BUILTINS
        .iter()
        .map(|(id, name, command, extensions)| LspServerConfig {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            command: command.iter().map(|part| (*part).to_owned()).collect(),
            extensions: extensions.iter().map(|ext| (*ext).to_owned()).collect(),
            disabled: false,
            env: BTreeMap::new(),
            initialization: None,
        })
        .collect()
}

type Builtin = (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

const BUILTINS: &[Builtin] = &[
    (
        "deno",
        "Deno",
        &["deno", "lsp"],
        &[".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"],
    ),
    (
        "typescript",
        "TypeScript",
        &["typescript-language-server", "--stdio"],
        &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"],
    ),
    ("vue", "Vue", &["vue-language-server", "--stdio"], &[".vue"]),
    (
        "eslint",
        "ESLint",
        &["vscode-eslint-language-server", "--stdio"],
        &[".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".vue"],
    ),
    (
        "oxlint",
        "Oxlint",
        &["oxlint", "--lsp"],
        &[".js", ".jsx", ".ts", ".tsx", ".vue"],
    ),
    (
        "biome",
        "Biome",
        &["biome", "lsp-proxy"],
        &[".js", ".jsx", ".ts", ".tsx", ".json", ".jsonc"],
    ),
    ("gopls", "gopls", &["gopls"], &[".go"]),
    (
        "ruby-lsp",
        "Ruby LSP",
        &["ruby-lsp"],
        &[".rb", ".rake", ".gemspec"],
    ),
    ("ty", "ty", &["ty", "server"], &[".py", ".pyi"]),
    (
        "pyright",
        "Pyright",
        &["pyright-langserver", "--stdio"],
        &[".py", ".pyi"],
    ),
    ("elixir-ls", "ElixirLS", &["elixir-ls"], &[".ex", ".exs"]),
    ("zls", "ZLS", &["zls"], &[".zig", ".zon"]),
    ("csharp", "C#", &["csharp-ls"], &[".cs"]),
    ("razor", "Razor", &["rzls"], &[".razor", ".cshtml"]),
    (
        "fsharp",
        "F#",
        &["fsautocomplete"],
        &[".fs", ".fsi", ".fsx"],
    ),
    (
        "sourcekit-lsp",
        "SourceKit-LSP",
        &["sourcekit-lsp"],
        &[".swift", ".m", ".mm"],
    ),
    ("rust", "rust-analyzer", &["rust-analyzer"], &[".rs"]),
    (
        "clangd",
        "clangd",
        &["clangd"],
        &[".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp", ".hxx"],
    ),
    (
        "svelte",
        "Svelte",
        &["svelteserver", "--stdio"],
        &[".svelte"],
    ),
    ("astro", "Astro", &["astro-ls", "--stdio"], &[".astro"]),
    ("jdtls", "Eclipse JDT", &["jdtls"], &[".java"]),
    (
        "kotlin-ls",
        "Kotlin",
        &["kotlin-language-server"],
        &[".kt", ".kts"],
    ),
    (
        "yaml-ls",
        "YAML",
        &["yaml-language-server", "--stdio"],
        &[".yaml", ".yml"],
    ),
    ("lua-ls", "Lua", &["lua-language-server"], &[".lua"]),
    (
        "php-intelephense",
        "Intelephense",
        &["intelephense", "--stdio"],
        &[".php"],
    ),
    (
        "prisma",
        "Prisma",
        &["prisma-language-server", "--stdio"],
        &[".prisma"],
    ),
    ("dart", "Dart", &["dart", "language-server"], &[".dart"]),
    ("ocaml-lsp", "OCaml", &["ocamllsp"], &[".ml", ".mli"]),
    (
        "bash",
        "Bash",
        &["bash-language-server", "start"],
        &[".sh", ".bash", ".zsh"],
    ),
    (
        "terraform",
        "Terraform",
        &["terraform-ls", "serve"],
        &[".tf", ".tfvars"],
    ),
    ("texlab", "TexLab", &["texlab"], &[".tex", ".bib"]),
    (
        "dockerfile",
        "Dockerfile",
        &["docker-langserver", "--stdio"],
        &[".dockerfile", "Dockerfile"],
    ),
    ("gleam", "Gleam", &["gleam", "lsp"], &[".gleam"]),
    (
        "clojure-lsp",
        "Clojure LSP",
        &["clojure-lsp", "serve"],
        &[".clj", ".cljs", ".cljc", ".edn"],
    ),
    ("nixd", "nixd", &["nixd"], &[".nix"]),
    ("tinymist", "Tinymist", &["tinymist"], &[".typ"]),
    (
        "haskell-language-server",
        "Haskell",
        &["haskell-language-server-wrapper", "--lsp"],
        &[".hs", ".lhs"],
    ),
    (
        "julials",
        "Julia",
        &[
            "julia",
            "--startup-file=no",
            "--history-file=no",
            "-e",
            "using LanguageServer; runserver()",
        ],
        &[".jl"],
    ),
];
