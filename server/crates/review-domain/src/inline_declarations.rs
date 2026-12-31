//! The ways code declares or brings in external code by itself, without a declaration file, by the file names each
//! applies to.

use std::sync::LazyLock;

use js::Regexp;

use crate::text::{is_line_terminator, is_space, lines, trim};

/// One way a file brings in external code by itself.
pub(crate) struct InlineDeclaration {
    files: Regexp,
    find: fn(&str) -> Vec<&str>,
}

impl InlineDeclaration {
    /// `files` matches the paths, in any letter case.
    fn new(files: &str, find: fn(&str) -> Vec<&str>) -> InlineDeclaration {
        InlineDeclaration { files: Regexp::new(files, "i"), find }
    }

    pub fn applies(&self, path: &str) -> bool {
        self.files.test(path)
    }

    /// The external references the content makes in this form, each as the text it is written with.
    pub fn references<'t>(&self, content: &'t str) -> Vec<&'t str> {
        (self.find)(content)
    }
}

/// Every registered form. A pattern of a quoted text takes each kind of quote as its own alternative, so a text ends at
/// the quote it opened with.
pub(crate) static INLINE_DECLARATIONS: LazyLock<Vec<InlineDeclaration>> = LazyLock::new(|| {
    vec![
        InlineDeclaration::new(r"\.(m?[jt]sx?|c[jt]s|vue|svelte|astro|mdx|html?)$", module_specifiers),
        InlineDeclaration::new(
            r"\.(html?|xhtml|vue|svelte|astro|[jt]sx|mdx|php|erb|ejs|hbs|handlebars|mustache|njk|liquid|jinja2?|j2|twig|cshtml|razor|jsp|gohtml|tmpl)$",
            markup_references,
        ),
        InlineDeclaration::new(r"\.(css|scss|sass|less|styl|pcss|postcss|vue|svelte|astro|html?)$", style_imports),
        InlineDeclaration::new(r"\.pyw?$", python_script_metadata),
        InlineDeclaration::new(r"\.(rb|rake)$", inline_gemfiles),
        InlineDeclaration::new(r"\.kts$", kotlin_script_annotations),
        InlineDeclaration::new(r"\.(groovy|gvy|gy|gsh)$", groovy_grapes),
        InlineDeclaration::new(r"\.(scala|sc|java)$", scala_dependencies),
        InlineDeclaration::new(r"\.ipynb$", notebook_installs),
        InlineDeclaration { files: Regexp::new(r"\.go$", ""), find: go_generators },
    ]
});

/// A module specifier or URL naming code outside the repository that no declaration file records: npm and JSR registry
/// specifiers, which Deno and Bun fetch by themselves, and absolute and protocol-relative URLs. Relative paths, bare
/// names a manifest resolves and built-in modules (`node:`, `bun:`) are not.
static EXTERNAL_SPECIFIER: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^(npm:|jsr:|https?:\/\/|\/\/)", "i"));

/// An absolute or protocol-relative URL, the only way a tag or a stylesheet loads code from elsewhere.
static EXTERNAL_URL: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^(https?:)?\/\/", "i"));

/// The non-empty text each match has in the first of the groups that took part, in order.
fn matches<'t>(content: &'t str, pattern: &Regexp, groups: &[usize]) -> Vec<&'t str> {
    pattern
        .all(content)
        .iter()
        .filter_map(|found| groups.iter().find_map(|group| found.get(*group)))
        .filter(|text| !text.is_empty())
        .collect()
}

/// JavaScript and TypeScript module specifiers, also inside components, MDX and HTML module scripts: static and dynamic
/// imports, re-exports, `require`, worker scripts, triple-slash references and the JSX import source pragma.
fn module_specifiers(content: &str) -> Vec<&str> {
    static SPECIFIER: LazyLock<Regexp> = LazyLock::new(|| {
        let keyword =
            r"\bfrom|\bimport|\brequire|\bimportScripts|\bnew\s+(?:Shared)?Worker|\bimport\.meta\.resolve";
        let quoted = r#"'([^'"`\s]+)'|"([^'"`\s]+)"|`([^'"`\s]+)`"#;
        Regexp::new(&format!(r"(?:{keyword})\s*\(?\s*(?:{quoted})"), "")
    });
    static REFERENCE: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(r#"\/\/\/\s*<reference\s+(?:types|path|lib)\s*=\s*(?:'([^'"]+)'|"([^'"]+)")"#, "")
    });
    static JSX_IMPORT_SOURCE: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"@jsxImportSource\s+(\S+)", ""));

    let mut found = matches(content, &SPECIFIER, &[1, 2, 3]);
    found.extend(matches(content, &REFERENCE, &[1, 2]));
    found.extend(matches(content, &JSX_IMPORT_SOURCE, &[1]));
    found.retain(|specifier| EXTERNAL_SPECIFIER.test(specifier));
    found
}

/// Script and stylesheet tags of markup, components and server templates, attributes on any line, and the URLs an import
/// map maps modules to.
fn markup_references(content: &str) -> Vec<&str> {
    static TAG: LazyLock<Regexp> = LazyLock::new(|| {
        let value = r#"'(.*?)'|"(.*?)"|`(.*?)`|([^\s>]+)"#;
        Regexp::new(&format!(r"<(script|link)\b[^>]*?\s(src|href)\s*=\s*\{{?\s*(?:{value})"), "is")
    });
    static IMPORT_MAP: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(r#"<script\b[^>]*\btype\s*=\s*['"]?importmap\b[^>]*>([\s\S]*?)<\/script>"#, "i")
    });
    static QUOTED: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r#"'([^'"\s]+)'|"([^'"\s]+)""#, ""));

    let mut found = Vec::new();
    for tag in TAG.all(content) {
        let script = tag.text(1).eq_ignore_ascii_case("script");
        let source = tag.text(2).eq_ignore_ascii_case("src");
        let url = (3..=6).find_map(|group| tag.get(group)).unwrap_or_default();
        if script == source && EXTERNAL_URL.test(url) {
            found.push(url);
        }
    }
    for map in IMPORT_MAP.all(content) {
        let mapped = matches(map.text(1), &QUOTED, &[1, 2]);
        found.extend(mapped.into_iter().filter(|specifier| EXTERNAL_SPECIFIER.test(specifier)));
    }
    found
}

/// Stylesheet imports of CSS and its preprocessors, also inside components and HTML.
fn style_imports(content: &str) -> Vec<&str> {
    static IMPORT: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(r#"@import\s+(?:url\(\s*)?(?:'([^'")\s;]+)'|"([^'")\s;]+)"|([^'")\s;]+))"#, "")
    });
    let mut found = matches(content, &IMPORT, &[1, 2, 3]);
    found.retain(|url| EXTERNAL_URL.test(url));
    found
}

/// Every line of a Python script's inline metadata blocks, whose dependencies a script runner installs.
fn python_script_metadata(content: &str) -> Vec<&str> {
    python_script_blocks(content)
        .into_iter()
        .flat_map(lines)
        .map(trim)
        .filter(|line| !line.is_empty() && *line != "#")
        .collect()
}

/// The contents of the inline metadata blocks of a Python script, as
/// `/^# \/\/\/ script[ \t]*\r?\n((?:^#(?:[ \t].*)?\r?\n)*?)^# \/\/\/[ \t]*$/gm` captures them.
fn python_script_blocks(content: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = content;
    loop {
        if let Some((block, after)) = python_script_block(rest) {
            blocks.push(block);
            rest = after;
        }
        // A block opens at the start of a line only.
        let Some((_, next)) = rest.split_once(is_line_terminator) else { return blocks };
        rest = next;
    }
}

/// The content of the block the text starts with, and what follows its closing line. A block opens with
/// `# /// script`, holds lines that are `#` alone or `#` followed by a space or tab, and closes at the first line that is
/// `# ///` with nothing but spaces and tabs after it.
fn python_script_block(text: &str) -> Option<(&str, &str)> {
    let block = after_line_break(skip_blanks(text.strip_prefix("# /// script")?))?;
    let mut rest = block;
    loop {
        if let Some(after) = rest.strip_prefix("# ///").map(skip_blanks)
            && (after.is_empty() || after.starts_with(is_line_terminator))
        {
            return Some((&block[..block.len() - rest.len()], after));
        }
        let mut line = rest.strip_prefix('#')?;
        if line.starts_with([' ', '\t']) {
            line = line.trim_start_matches(|character| !is_line_terminator(character));
        }
        rest = after_line_break(line)?;
    }
}

fn skip_blanks(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// What follows the `\n` or `\r\n` the text starts with.
fn after_line_break(text: &str) -> Option<&str> {
    text.strip_prefix("\r\n").or_else(|| text.strip_prefix('\n'))
}

/// Every line of each Ruby `bundler/inline` block, `gemfile do … end` or `gemfile { … }`, whose gems Bundler installs when
/// the script runs. A block runs to the line that closes it, nested `do` blocks, conditionals and braces included, or to
/// the end of the file when nothing closes it; comments are left out.
fn inline_gemfiles(content: &str) -> Vec<&str> {
    static STARTS: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^gemfile\b.*(\bdo\b(\s*\|[^|]*\|)?$|\{)", ""));

    let mut found = Vec::new();
    let mut code = lines(content).into_iter().map(|line| trim(without_ruby_comment(line)));
    while let Some(start) = code.find(|line| STARTS.test(line)) {
        let mut depth = 0;
        for line in std::iter::once(start).chain(&mut code) {
            if !line.is_empty() {
                found.push(line);
            }
            depth += ruby_blocks_opened(line);
            if depth <= 0 {
                break;
            }
        }
    }
    found
}

/// How many Ruby blocks the line opens, less those it closes.
fn ruby_blocks_opened(line: &str) -> isize {
    static OPENS_DO: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"\bdo\b(\s*\|[^|]*\|)?$", ""));
    static OPENS: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^(if|unless|case|while|until|begin)\b", ""));
    static ENDS: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^end\b", ""));

    let count = |found: bool| isize::from(found);
    let braces = |brace: char| line.matches(brace).count() as isize;
    count(OPENS_DO.test(line)) + count(OPENS.test(line)) - count(ENDS.test(line)) + braces('{') - braces('}')
}

/// The line up to its comment: the first `#` at the line start or after white space that opens no interpolation. The white
/// space before it goes too. A `#` followed by another line end within the line is none.
fn without_ruby_comment(line: &str) -> &str {
    let last_end = line.rfind(is_line_terminator);
    let comments = |hash: usize| !line[hash + 1..].starts_with('{') && last_end.is_none_or(|end| end < hash);
    if line.starts_with('#') && comments(0) {
        return "";
    }
    for (at, character) in line.char_indices() {
        let next = at + character.len_utf8();
        if is_space(character) && line[next..].starts_with('#') && comments(next) {
            return &line[..at];
        }
    }
    line
}

/// Kotlin script dependency and repository annotations.
fn kotlin_script_annotations(content: &str) -> Vec<&str> {
    static ANNOTATION: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"(@file\s*:\s*(?:DependsOn|Repository)\s*\([^)]*\))", ""));
    matches(content, &ANNOTATION, &[1])
}

/// Groovy Grape annotations.
fn groovy_grapes(content: &str) -> Vec<&str> {
    static GRAB: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(@Grab(?:Resolver|Config)?\s*\([^)]*\))", ""));
    matches(content, &GRAB, &[1])
}

/// Scala CLI directives of Scala and Java sources, and Ammonite `$ivy` imports.
fn scala_dependencies(content: &str) -> Vec<&str> {
    static DIRECTIVE: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(r"^[ \t]*(\/\/>[ \t]*using[ \t]+\S*(?:dep|lib|repo|repositor|plugin)\S*[ \t]+.*?)[ \t]*$", "i")
    });
    static AMMONITE: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(\bimport\s+\$(?:ivy|dep)\.\S+)", ""));

    let directives = content.split(is_line_terminator).flat_map(|line| matches(line, &DIRECTIVE, &[1]));
    directives.chain(matches(content, &AMMONITE, &[1])).collect()
}

/// Package installs a notebook cell runs.
fn notebook_installs(content: &str) -> Vec<&str> {
    static INSTALL: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(
            r#"([%!]\s*(?:pip3?|conda|mamba|micromamba|uv\s+pip|poetry|npm|yarn|pnpm)\s+(?:install|add)\b[^"\\\n]*)"#,
            "",
        )
    });
    matches(content, &INSTALL, &[1])
}

/// Go generators run at a module version no go.mod records.
fn go_generators(content: &str) -> Vec<&str> {
    static GENERATE: LazyLock<Regexp> =
        LazyLock::new(|| Regexp::new(r"\/\/go:generate\s+go\s+run\s+(\S+@\S+)", ""));
    matches(content, &GENERATE, &[1])
}
