//! What the agent is told about where it runs: a short text, written per
//! run and mounted read-only where the harness reads standing instructions.

/// The facts of a run that the agent should know.
pub(crate) struct Facts<'a> {
    /// The repo's folder name (or the folder holding the repos); none on a
    /// scratch run.
    pub(crate) repo: Option<&'a str>,
    /// On a scratch run with --persist: the name of the user's folder that is
    /// mounted as the scratch space, so what is written there is kept.
    pub(crate) persisted: Option<&'a str>,
    /// On an --org run: the repos, each a folder in `folder`.
    pub(crate) repos: &'a [String],
    /// Where the repo or scratch space is in the container.
    pub(crate) folder: &'a str,
    pub(crate) internet: bool,
    /// `owner/repo` on a --github run.
    pub(crate) github: Option<&'a str>,
    /// Whether `pen-image` can reach an image provider (`--sdcpp`).
    pub(crate) images: bool,
    pub(crate) tasks: bool,
    /// Extra packages in the image: `tools` and the groups chosen for the run.
    pub(crate) tools: &'a [String],
}

pub(crate) fn text(facts: &Facts) -> String {
    let mut out = String::from(
        "# Where you are running\n\n\
         You are in a playpen sandbox: a locked-down container. The limits below are\n\
         enforced from outside it. They are not faults to work around; when one stops\n\
         you, say so and carry on with what can be done.\n\n",
    );
    out += &match facts.repo {
        Some(name) if !facts.repos.is_empty() => format!(
            "- **Files:** `{at}` is the user's folder `{name}`, live, holding these git\n  \
             repos, each in a folder of its own: {}. Run git and `gh` inside a repo's\n  \
             folder. New repos cannot be made here: `git init` and `git clone` fail.\n  \
             Everything outside `{at}` is thrown away when the session ends.\n",
            facts.repos.join(", "),
            at = facts.folder
        ),
        Some(repo) => format!(
            "- **Files:** `{folder}` is the user's repo `{repo}`, live. Everything else here\n  \
             is thrown away when the session ends, so keep work in `{folder}`.\n",
            folder = facts.folder
        ),
        None => match facts.persisted {
            Some(name) => format!(
                "- **Files:** `{folder}` is the user's folder `{name}`, live, not a git repo. What\n  \
                 you write here is kept. Everything outside `{folder}` is thrown away when the\n  \
                 session ends.\n",
                folder = facts.folder
            ),
            None => "- **Files:** `/workspace` is a scratch space, not a git repo. Unless the user said\n  \
                     it is kept, it is thrown away when the session ends.\n"
                .to_string(),
        },
    };
    out += "- **Secrets:** secret files (`.env`, `*.pem`, `*.key`, `credentials.json`, `secrets/`\n  \
            and others the user chose) do not exist here and cannot be created. If the\n  \
            work needs one, say so; do not make a substitute.\n";
    if facts.repo.is_some() {
        out += "  One that git tracks shows as deleted in `git status`. It is not: never stage\n  \
                or commit such a deletion. Add files by name, not with `git add -A` or\n  \
                `git commit -a`. One you can see cannot be changed.\n";
    }
    if facts.repo.is_some() {
        out += "- **Packages:** every `node_modules` folder here is the sandbox's own: built for\n  \
                Linux, kept between sessions, and separate from the user's, which is never\n  \
                used. Fill it with the repo's package manager (`npm ci`, `pnpm install`).\n";
        if !facts.internet {
            out += "  That needs the internet, which this session does not have: if packages are\n  \
                    missing, tell the user to start a session with `--internet`.\n";
        }
    }
    out += match (facts.internet, facts.github.is_some()) {
        (true, _) => {
            "- **Network:** the public internet is reachable through a proxy (the proxy\n  \
             variables are set). The user's own network and machine are not.\n"
        }
        (false, true) => {
            "- **Network:** only `github.com` and `api.github.com` are reachable, over HTTPS.\n  \
             Package installs, downloads and other sites fail.\n"
        }
        (false, false) => {
            "- **Network:** there is no internet. Package installs, downloads and web requests\n  \
             fail; work with what is in the container and the repo.\n"
        }
    };
    out += &match (facts.github, facts.repo) {
        (Some(remote), _) => format!(
            "- **Git and GitHub:** you can commit here, and change `origin` ({remote}). `gh` works\n  \
             there only. `.git/hooks` and `.git/config` cannot be changed, except to add\n  \
             branches and GitHub remotes. Never leave a rebase unfinished. Other GitHub\n  \
             hosts (logs, release downloads) are out of reach.\n\
             - **Publish commits through the API, not with `git push`.** There is no signing\n  \
             key here, so a pushed commit is unsigned, and the user's repos need verified\n  \
             ones. A commit made through the API is signed by GitHub. With `gh api`, under\n  \
             `repos/OWNER/REPO/`:\n  \
             1. `git/blobs`: one per changed file (base64 content).\n  \
             2. `git/trees`: `base_tree` is the parent commit's tree; one entry per file with\n     \
             its path, mode, `type: blob` and blob `sha` (`sha: null` deletes it).\n  \
             3. `git/commits`: `message`, `tree` and `parents` only. Naming an author or a\n     \
             committer leaves it unsigned.\n  \
             4. `git/refs`: create the branch, or PATCH `git/refs/heads/BRANCH` to the commit.\n  \
             5. `git fetch origin`, then `git reset origin/BRANCH`, so your branch is that commit.\n  \
             One API commit per commit you want in the history. Check with\n  \
             `gh api repos/OWNER/REPO/commits/SHA --jq .commit.verification.verified`.\n"
        ),
        (None, Some(_)) => "- **Git:** `.git` is read-only. You can read history and diffs, but not commit,\n  \
                            switch branches or push. Leave changes in the working tree and tell the user.\n"
            .to_string(),
        (None, None) => String::new(),
    };
    if !facts.tools.is_empty() {
        out += &format!(
            "- **Tools:** besides the usual ones, these packages are installed: {}.\n",
            facts.tools.join(", ")
        );
        if facts.tools.iter().any(|tool| tool.contains(':')) {
            out += "  The `npm:` and `pip:` ones are installed globally: their commands are on the\n  \
                    PATH, so run those instead of `npx` or `pip install`.\n";
        }
    }
    if facts.images {
        out += "- **Images:** `pen-image -o FILE PROMPT` makes an image with the image model on\n  \
                the user's Mac and saves it to FILE (`.png`, `.jpg` or `.webp`). `pen-image -h`\n  \
                shows how to set the size and count, or change an image you have. One image\n  \
                can take minutes: if your shell tool has a timeout, give it 10 minutes.\n";
    }
    if facts.tasks {
        out += "\n## Working with other agents\n\n\
                `pen-task NAME [PROMPT]` opens another agent like you in a pane beside this one,\n\
                where the user can see it (`pen-task --tab NAME` for a new tab). NAME is letters,\n\
                digits, `-` and `_`; PROMPT is its first message. `pen-task --list` names the tasks\n\
                running, and `pen-task --close NAME` ends one and closes its pane.\n\n\
                - A task runs in this same sandbox, on these same files, under these same limits.\n  \
                It has no memory of your conversation: put everything it needs in PROMPT.\n\
                - **Work asynchronously.** Do not wait, sleep or poll for a task to come up or to\n  \
                finish. In PROMPT, tell it to message you as soon as it is running, to report\n  \
                progress as it goes, and to say when it is done or blocked; say how to reach\n  \
                you. Then get on with your own work and deal with its messages as they arrive.\n\
                - To message a task, use your own agent-messaging tools if you have them. It may\n  \
                be listed there under a title of its own and not NAME, so list the agents\n  \
                first. It knows its NAME and gives it when asked. Without such tools, agree on\n  \
                a file to write to.\n\
                - All agents share one checkout: agree on who changes which files, and do not\n  \
                switch branches under one another.\n\
                - Close a task you started once it has told you it is done; do not close on a timer.\n  \
                Reply to a task at the address its message came from.\n\n\
                **If the environment variable `PLAYPEN_TASK` is set, you are one of those tasks**,\n\
                started by another agent, and your first message is its brief.\n\n\
                - `PLAYPEN_TASK` is your name. Give it whenever you introduce yourself or answer\n  \
                another agent: it is the name used to close your pane.\n\
                - As soon as you are running, message the agent that started you to say so. Do\n  \
                not wait to be asked.\n\
                - Report progress as you go, at each step worth knowing about, and at once when\n  \
                you are done or blocked. Keep each report short.\n\
                - Expect others to be changing files here meanwhile, and leave your result where\n  \
                the brief says.\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_matches_the_run() {
        let plain = text(&Facts {
            repo: Some("site"),
            persisted: None,
            repos: &[],
            folder: "/workspace/site",
            internet: false,
            github: None,
            images: false,
            tasks: false,
            tools: &[],
        });
        assert!(
            plain.contains("`/workspace/site` is the user's repo `site`")
                && plain.contains("no internet")
                && plain.contains("read-only")
        );
        assert!(!plain.contains("pen-task") && !plain.contains("gh"));
        assert!(plain.contains("never stage"));
        let full = text(&Facts {
            repo: Some("site"),
            persisted: None,
            repos: &[],
            folder: "/workspace/site",
            internet: false,
            github: Some("me/site"),
            images: true,
            tasks: true,
            tools: &["jq".to_string()],
        });
        assert!(full.contains("only `github.com`") && full.contains("(me/site)") && full.contains("pen-task"));
        assert!(!full.contains("read-only"));
        assert!(full.contains("git/commits") && !plain.contains("git/commits"));
        assert!(full.contains("installed: jq.") && !plain.contains("Tools"));
        assert!(full.contains("`pen-image -o FILE PROMPT`") && !plain.contains("pen-image"));
        assert!(!full.contains("installed globally"));
        let scratch = text(&Facts {
            repo: None,
            persisted: None,
            repos: &[],
            folder: "/workspace",
            internet: true,
            github: None,
            images: false,
            tasks: false,
            tools: &[],
        });
        assert!(scratch.contains("scratch space") && scratch.contains("through a proxy") && !scratch.contains("Git"));
        assert!(!scratch.contains("never stage"));
        assert!(scratch.contains("Unless the user said\n  it is kept, it is thrown away"));
        let persisted = text(&Facts {
            repo: None,
            persisted: Some("notes"),
            repos: &[],
            folder: "/workspace",
            internet: false,
            github: None,
            images: false,
            tasks: false,
            tools: &[],
        });
        assert!(
            persisted.contains("`/workspace` is the user's folder `notes`, live, not a git repo")
                && persisted.contains("What\n  you write here is kept.")
        );
        assert!(
            !persisted.contains("scratch space") && !persisted.contains("never stage") && !persisted.contains("Git")
        );
        let repos = ["api".to_string(), "web".to_string()];
        let org = text(&Facts {
            repo: Some("acme"),
            persisted: None,
            repos: &repos,
            folder: "/workspace/acme",
            internet: false,
            github: Some("2 repos of acme"),
            images: false,
            tasks: false,
            tools: &[],
        });
        assert!(
            org.contains("`/workspace/acme` is the user's folder `acme`")
                && org.contains("api, web")
                && org.contains("(2 repos of acme)")
        );
    }
}
