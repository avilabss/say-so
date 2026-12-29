//! What can be set, all of it in the environment. deploy/README.md lists it for whoever runs the server.
use std::{env, net::SocketAddr, path::PathBuf};

pub struct Settings {
    pub data: PathBuf,
    pub public: SocketAddr,
    pub private: SocketAddr,
    /// GlitchTip's address for one project, with its key: http://key@host:8000/1
    pub glitchtip: Option<String>,
    pub github: Option<GitHub>,
}

pub struct GitHub {
    /// Its client ID or number
    pub app: String,
    /// The private key as GitHub hands it out
    pub key: String,
    /// The repository of each app
    pub issues: Vec<(String, String)>,
    pub api: String,
}

impl Settings {
    pub fn read() -> Result<Settings, String> {
        Self::from(|name| env::var(name).ok())
    }

    fn from(value: impl Fn(&str) -> Option<String>) -> Result<Settings, String> {
        // Compose hands on what isn't set as an empty text
        let value = |name: &str| value(name).map(|text| text.trim().to_owned()).filter(|text| !text.is_empty());
        let address = |name: &str, usual: &str| {
            let text = value(name).unwrap_or(usual.into());
            text.parse().map_err(|_| format!("{name} is not an address with a port: {text}"))
        };
        let issues = value("SAY_SO_GITHUB_ISSUES").unwrap_or_default();
        let issues = issues.split([',', ' ', '\n']).filter(|pair| !pair.is_empty()).map(|pair| {
            let (app, repository) =
                pair.split_once('=').ok_or(format!("SAY_SO_GITHUB_ISSUES needs app=owner/name, not {pair}"))?;
            Ok((app.to_owned(), is_repository(repository)?))
        });
        let issues: Vec<_> = issues.collect::<Result<_, String>>()?;
        for (i, (app, repository)) in issues.iter().enumerate() {
            // How many issues an app got today has to be read back from one place before it gets another
            if issues[..i].iter().any(|(known, _)| known == app) {
                return Err(format!("SAY_SO_GITHUB_ISSUES has more than one repository for {app}"));
            }
            // The same one for GitHub but two for us, so its issues would count twice
            if issues[..i].iter().any(|(_, known)| known != repository && known.eq_ignore_ascii_case(repository)) {
                return Err(format!("SAY_SO_GITHUB_ISSUES has {repository} in two spellings"));
            }
        }
        let github = match (value("SAY_SO_GITHUB_APP"), value("SAY_SO_GITHUB_KEY")) {
            (Some(app), Some(key)) => {
                Some(GitHub { app, key, issues, api: value("SAY_SO_GITHUB_API").unwrap_or("https://api.github.com".into()) })
            }
            (None, None) if issues.is_empty() => None,
            _ => return Err("GitHub needs both SAY_SO_GITHUB_APP and SAY_SO_GITHUB_KEY".into()),
        };
        Ok(Settings {
            data: value("SAY_SO_DATA").unwrap_or("data".into()).into(),
            public: address("SAY_SO_PUBLIC", "127.0.0.1:8080")?,
            private: address("SAY_SO_PRIVATE", "127.0.0.1:8081")?,
            glitchtip: value("SAY_SO_GLITCHTIP"),
            github,
        })
    }
}

fn is_repository(name: &str) -> Result<String, String> {
    let part = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    match name.split_once('/') {
        Some((owner, repository)) if part(owner) && part(repository) => Ok(name.into()),
        _ => Err(format!("SAY_SO_GITHUB_ISSUES needs a repository like owner/name, not {name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(all: &[(&str, &str)]) -> Result<Settings, String> {
        Settings::from(|name| all.iter().find(|(known, _)| *known == name).map(|(_, value)| value.to_string()))
    }

    #[test]
    fn nothing_set_is_a_server_that_only_counts() {
        let settings = read(&[("SAY_SO_GITHUB_APP", ""), ("SAY_SO_GLITCHTIP", "")]).unwrap();
        assert!(settings.github.is_none() && settings.glitchtip.is_none());
        assert_eq!(settings.public.to_string(), "127.0.0.1:8080");
    }

    #[test]
    fn github_is_set_whole_or_not_at_all() {
        let whole = [("SAY_SO_GITHUB_APP", "1"), ("SAY_SO_GITHUB_KEY", "k"), ("SAY_SO_GITHUB_ISSUES", "one=me/one, two=me/two")];
        let github = read(&whole).unwrap().github.unwrap();
        assert_eq!(github.issues, [("one".into(), "me/one".into()), ("two".into(), "me/two".into())]);
        for wrong in [&whole[1..], &whole[2..], &[("SAY_SO_GITHUB_ISSUES", "me/one")]] {
            assert!(read(wrong).is_err(), "{wrong:?}");
        }
        for issues in ["one=me/one, one=me/two", "one=me/one, two=me/One", "one=me/../x"] {
            assert!(read(&[whole[0], whole[1], ("SAY_SO_GITHUB_ISSUES", issues)]).is_err(), "{issues}");
        }
    }
}
