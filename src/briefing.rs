//! What the agent is told about where it runs: a short text, written per
//! run and mounted read-only where the harness reads standing instructions.

/// The facts of a run that the agent should know.
pub(crate) struct Facts<'a> {
    /// The repo's folder name (or the folder holding the repos); none on a
    /// scratch run.
    pub(crate) repo: Option<&'a str>,
    /// On an --org run: the repos, each a folder in `/workspace`.
    pub(crate) repos: &'a [String],
    pub(crate) internet: bool,
    /// `owner/repo` on a --github run.
    pub(crate) github: Option<&'a str>,
    pub(crate) tasks: bool,
}

pub(crate) fn text(facts: &Facts) -> String {
    let mut out = String::from(
        "# Where you are running\n\n\
         You are in a playpen sandbox: a locked-down container. The limits below are\n\
         enforced from outside it. They are not faults to work around; when one stops\n\
         you, say so and carry on with what can be done.\n\n",
    );
    out += &match facts.repo {
        Some(folder) if !facts.repos.is_empty() => format!(
            "- **Files:** `/workspace` is the user's folder `{folder}`, live, holding these git\n  \
             repos, each in a folder of its own: {}. Run git and `gh` inside a repo's\n  \
             folder. New repos cannot be made here: `git init` and `git clone` fail.\n  \
             Everything outside `/workspace` is thrown away when the session ends.\n",
            facts.repos.join(", ")
        ),
        Some(repo) => format!(
            "- **Files:** `/workspace` is the user's repo `{repo}`, live. Everything else here\n  \
             is thrown away when the session ends, so keep work in `/workspace`.\n"
        ),
        None => "- **Files:** `/workspace` is a scratch space, not a git repo. Unless the user said\n  \
                 it is kept, it is thrown away when the session ends.\n"
            .to_string(),
    };
    out += "- **Secrets:** secret files (`.env`, `*.pem`, `*.key`, `credentials.json`, `secrets/`\n  \
            and others the user chose) do not exist here and cannot be created. If the\n  \
            work needs one, say so; do not make a substitute.\n";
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
            "- **Git and GitHub:** you can commit, and push to `origin` ({remote}). `gh` works\n  \
             there only. Commits are unsigned. `.git/hooks` and `.git/config` cannot be\n  \
             changed, except to add branches and GitHub remotes. Never leave a rebase\n  \
             unfinished. Other GitHub hosts (logs, release downloads) are out of reach.\n"
        ),
        (None, Some(_)) => "- **Git:** `.git` is read-only. You can read history and diffs, but not commit,\n  \
                            switch branches or push. Leave changes in the working tree and tell the user.\n"
            .to_string(),
        (None, None) => String::new(),
    };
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
            repos: &[],
            internet: false,
            github: None,
            tasks: false,
        });
        assert!(plain.contains("repo `site`") && plain.contains("no internet") && plain.contains("read-only"));
        assert!(!plain.contains("pen-task") && !plain.contains("gh"));
        let full = text(&Facts {
            repo: Some("site"),
            repos: &[],
            internet: false,
            github: Some("me/site"),
            tasks: true,
        });
        assert!(full.contains("only `github.com`") && full.contains("(me/site)") && full.contains("pen-task"));
        assert!(!full.contains("read-only"));
        let scratch = text(&Facts {
            repo: None,
            repos: &[],
            internet: true,
            github: None,
            tasks: false,
        });
        assert!(scratch.contains("scratch space") && scratch.contains("through a proxy") && !scratch.contains("Git"));
        let repos = ["api".to_string(), "web".to_string()];
        let org = text(&Facts {
            repo: Some("acme"),
            repos: &repos,
            internet: false,
            github: Some("2 repos of acme"),
            tasks: false,
        });
        assert!(org.contains("folder `acme`") && org.contains("api, web") && org.contains("(2 repos of acme)"));
    }
}
