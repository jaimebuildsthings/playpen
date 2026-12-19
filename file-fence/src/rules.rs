//! Hide patterns: which names are secrets. Shared by `pen` (to list what is
//! hidden) and the file fence (to enforce it).
//!
//! Patterns are a small subset of gitignore, matched without regard to case:
//!   name       a file or folder with that name, at any depth (globs allowed)
//!   name/      folders only
//!   a/b        a path from the repo root (also with a leading /)
//!   **/a/b     that path at any depth
//!   !pattern   exception; the last matching line wins

#[allow(dead_code)]
pub const DEFAULT_PATTERNS: &str = "\
.env
.env.*
!.env.example
!.env.sample
!.env.template
!.env.dist
!.env.defaults
!.env.*.example
!.env.*.sample
!.env.*.template
*.pem
*.key
credentials.json
secrets/
";

const MATCH: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: false,
    require_literal_separator: false,
    require_literal_leading_dot: false,
};

pub struct Rule {
    #[allow(dead_code)]
    pub text: String,
    negate: bool,
    dir_only: bool,
    anchored: bool,
    any_depth: bool,
    glob: glob::Pattern,
}

impl Rule {
    fn parse(line: &str) -> Result<Rule, String> {
        let mut pattern = line;
        let negate = pattern.starts_with('!');
        if negate {
            pattern = &pattern[1..];
        }
        let dir_only = pattern.ends_with('/');
        pattern = pattern.trim_end_matches('/');
        // `**/a/b` matches a/b at any depth; `a/b` only from the repo root.
        let mut any_depth = false;
        while let Some(rest) = pattern.strip_prefix("**/") {
            pattern = rest;
            any_depth = true;
        }
        let anchored = pattern.contains('/');
        let glob = glob::Pattern::new(pattern.trim_start_matches('/'))
            .map_err(|e| format!("bad hide pattern '{line}': {}", e.msg))?;
        Ok(Rule {
            text: line.to_string(),
            negate,
            dir_only,
            anchored,
            any_depth,
            glob,
        })
    }

    fn matches(&self, rel: &str, name: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        if !self.anchored {
            return self.glob.matches_with(name, MATCH);
        }
        if self.glob.matches_with(rel, MATCH) {
            return true;
        }
        self.any_depth
            && rel
                .match_indices('/')
                .any(|(i, _)| self.glob.matches_with(&rel[i + 1..], MATCH))
    }
}

pub fn parse_patterns(text: &str) -> Result<Vec<Rule>, String> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.trim_matches(['!', '/']).is_empty())
        .map(Rule::parse)
        .collect()
}

/// The rule that makes this path a secret, if any.
pub fn find_match<'a>(rules: &'a [Rule], rel: &str, name: &str, is_dir: bool) -> Option<&'a Rule> {
    let mut hit = None;
    for rule in rules {
        if rule.matches(rel, name, is_dir) {
            hit = if rule.negate { None } else { Some(rule) };
        }
    }
    hit
}
