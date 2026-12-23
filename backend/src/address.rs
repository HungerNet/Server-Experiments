//! Recognizes values that point to another machine, whatever the setting is called.

use regex::Regex;
use std::{
    net::{Ipv4Addr, Ipv6Addr},
    ops::Range,
    sync::LazyLock,
};

static HOST_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i:(?:hosts?|hostname|address|addresses|endpoints?|uri|domain|servers?)$|(?:^|[-_. ])ips?$)|[a-z]I[Pp]s?$",
    )
    .unwrap()
});
/// Lists and tables whose entries have names of their own, such as Velocity's `[servers]`.
static HOST_PARENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:servers|hosts|addresses|endpoints)$").unwrap());
/// Settings that choose where a server listens, instead of where it connects to.
static LISTEN_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)bind|listen").unwrap());
static HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9_-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9_-]*[A-Za-z0-9])?)*\.?$")
        .unwrap()
});
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^([A-Za-z][A-Za-z0-9+.-]*)://([^/\s?#"']+)[^\s"']*$"#).unwrap());

/// Endings that make a bare name a host. Common words and file extensions are left out, because
/// configs are full of names such as `block.id` and `config.zip`.
const HOST_ENDINGS: [&str; 62] = [
    "ae",
    "app",
    "ar",
    "at",
    "au",
    "be",
    "bg",
    "biz",
    "br",
    "ca",
    "cc",
    "ch",
    "cl",
    "cloud",
    "cn",
    "co",
    "com",
    "corp",
    "cz",
    "de",
    "dev",
    "dk",
    "edu",
    "es",
    "eu",
    "fi",
    "fr",
    "gg",
    "gov",
    "gr",
    "hk",
    "hu",
    "ie",
    "il",
    "internal",
    "intranet",
    "io",
    "it",
    "jp",
    "kr",
    "lan",
    "local",
    "localdomain",
    "me",
    "mx",
    "net",
    "nl",
    "nz",
    "org",
    "pl",
    "pt",
    "ro",
    "ru",
    "se",
    "sg",
    "sk",
    "tr",
    "tv",
    "ua",
    "uk",
    "us",
    "xyz",
];
/// Public services that belong to nobody's production, so links to them are only noise.
const PUBLIC_DOMAINS: [&str; 27] = [
    "bstats.org",
    "bukkit.org",
    "crafatar.com",
    "curseforge.com",
    "discord.com",
    "discord.gg",
    "discordapp.com",
    "enginehub.org",
    "fabricmc.net",
    "forgecdn.net",
    "github.com",
    "githubusercontent.com",
    "gitlab.com",
    "json-schema.org",
    "maven.org",
    "mc-heads.net",
    "minecraft.net",
    "minecraftforge.net",
    "minecraftservices.com",
    "minotar.net",
    "modrinth.com",
    "mojang.com",
    "neoforged.net",
    "papermc.io",
    "quiltmc.org",
    "schemastore.org",
    "spigotmc.org",
];

#[derive(Debug, Eq, PartialEq)]
pub struct Address {
    /// Where it points, without credentials, paths, or queries, which can hold secrets.
    pub preview: String,
    pub replacement: String,
    pub has_credentials: bool,
}

/// What surrounds a value and helps to tell what it is.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub path: &'a str,
    pub key: &'a str,
    /// The list or table that the value is in.
    pub parent: &'a str,
}

enum Host {
    /// Points to the server itself, to nowhere, or to a public service.
    Harmless,
    V4,
    V6,
    Name {
        has_dot: bool,
        is_known: bool,
    },
}

fn parse_host(host: &str) -> Option<Host> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        let is_harmless =
            ip.is_loopback() || ip.octets()[0] == 0 || ip.is_multicast() || ip.octets()[0] == 255;
        return Some(match is_harmless {
            true => Host::Harmless,
            false => Host::V4,
        });
    }

    let unscoped = host.split('%').next().unwrap_or(host);
    if let Ok(ip) = unscoped.parse::<Ipv6Addr>() {
        let is_harmless = ip.is_loopback() || ip.is_unspecified() || ip.is_multicast();
        return Some(match (is_harmless, ip.to_ipv4_mapped()) {
            (true, _) => Host::Harmless,
            (false, Some(ip)) if ip.is_loopback() || ip.is_unspecified() => Host::Harmless,
            _ => Host::V6,
        });
    }

    if !HOST.is_match(host) {
        return None;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let is_public = PUBLIC_DOMAINS.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    });
    if host == "localhost" || host.ends_with(".localhost") || is_public {
        return Some(Host::Harmless);
    }
    let ending = host.rsplit('.').next().unwrap_or(&host);
    if !host.bytes().any(|byte| byte.is_ascii_alphabetic())
        || ending.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }

    Some(Host::Name {
        has_dot: host.contains('.'),
        is_known: host.contains('.') && HOST_ENDINGS.contains(&ending),
    })
}

/// Splits `host:port`, `[v6]:port`, and a bare host of any kind.
fn split_port(text: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = text.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        host.split('%').next()?.parse::<Ipv6Addr>().ok()?;
        return match rest.strip_prefix(':') {
            Some(port) => Some((host, Some(port.parse().ok()?))),
            None => rest.is_empty().then_some((host, None)),
        };
    }

    match text.split_once(':') {
        Some((host, port)) if !port.contains(':') => Some((host, Some(port.parse().ok()?))),
        _ => Some((text, None)),
    }
}

/// `None` when the text is not an address, `Some(None)` when it is a harmless one.
fn parse(context: Context, text: &str) -> Option<Option<Address>> {
    let url = URL.captures(text);
    let (scheme, authority) = match &url {
        Some(captures) => (Some(&captures[1]), captures.get(2)?.as_str()),
        None => (None, text),
    };
    if scheme.is_some_and(|scheme| ["file", "jar", "classpath"].contains(&scheme)) {
        return None;
    }
    let (has_credentials, authority) = match authority.rsplit_once('@') {
        Some((_, rest)) if scheme.is_some() => (true, rest),
        Some(_) => return None,
        None => (false, authority),
    };

    let (host, port) = split_port(authority)?;
    let host_kind = parse_host(host)?;
    let is_host_setting = HOST_KEY.is_match(context.key) || HOST_PARENT.is_match(context.parent);
    let is_address = match &host_kind {
        _ if scheme.is_some() || is_host_setting && port.is_some() => true,
        Host::Harmless | Host::V6 => true,
        // `1.20.1.3` is usually a version.
        Host::V4 => port.is_some() || !context.key.to_ascii_lowercase().contains("version"),
        Host::Name { has_dot, is_known } => {
            *is_known || *has_dot && is_host_setting || port.is_some_and(|port| port >= 1024)
        }
    };
    if !is_address {
        return None;
    }

    let is_harmless = matches!(host_kind, Host::Harmless);
    if is_harmless && !has_credentials {
        return Some(None);
    }

    let scheme = scheme.map_or(String::new(), |scheme| format!("{scheme}://"));
    let port = port.map_or(String::new(), |port| format!(":{port}"));
    let is_bracketed = authority.starts_with('[');
    let is_listening = LISTEN_KEY.is_match(context.key) || LISTEN_KEY.is_match(context.parent);
    let replacement = match host_kind {
        _ if context.path.rsplit('/').next() == Some("server.properties")
            && context.key == "server-ip" =>
        {
            String::new()
        }
        Host::Harmless => format!(
            "{scheme}{}{port}",
            &authority[..authority.len() - port.len()]
        ),
        Host::V6 => {
            let host = if is_listening { "::" } else { "::1" };
            match is_bracketed {
                true => format!("{scheme}[{host}]{port}"),
                false => format!("{scheme}{host}{port}"),
            }
        }
        _ if is_listening => format!("{scheme}0.0.0.0{port}"),
        _ => format!("{scheme}127.0.0.1{port}"),
    };

    Some(Some(Address {
        preview: format!("{scheme}{authority}"),
        replacement,
        has_credentials,
    }))
}

/// Finds the address that a value consists of, or every address in a list of them.
pub fn find(context: Context, value: &str) -> Vec<(Range<usize>, Address)> {
    // Bans name the players' addresses, and nothing connects to them.
    if context.path.rsplit('/').next() == Some("banned-ips.json") || context.key == "$schema" {
        return Vec::new();
    }
    if let Some(address) = parse(context, value) {
        return address
            .map(|address| (0..value.len(), address))
            .into_iter()
            .collect();
    }

    let is_list = value.starts_with('[') && value.ends_with(']') && value.len() > 1;
    let separators = |c: char| matches!(c, ',' | ';') || c.is_whitespace();
    if !is_list && !value.contains(separators) {
        return Vec::new();
    }

    let content = match is_list {
        true => 1..value.len() - 1,
        false => 0..value.len(),
    };
    let mut found = Vec::new();
    let mut position = content.start;
    for part in value[content].split(separators) {
        let start = position;
        position += part.len() + 1;
        let text = part.trim_matches(['"', '\'']);
        if text.is_empty() {
            continue;
        }
        let start = start + part.len() - part.trim_start_matches(['"', '\'']).len();
        match parse(context, text) {
            Some(Some(address)) => found.push((start..start + text.len(), address)),
            Some(None) => {}
            // A sentence that mentions an address is not a list.
            None if !is_list => return Vec::new(),
            None => {}
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replaced(key: &str, parent: &str, value: &str) -> String {
        let context = Context {
            path: "config/a.yml",
            key,
            parent,
        };
        let mut result = value.to_string();
        for (range, address) in find(context, value).into_iter().rev() {
            result.replace_range(range, &address.replacement);
        }

        result
    }

    #[test]
    fn addresses_are_found_whatever_the_key_is() {
        for (value, expected) in [
            ("10.0.0.5", "127.0.0.1"),
            ("10.0.0.5:3306", "127.0.0.1:3306"),
            ("db.example.net", "127.0.0.1"),
            ("DB.Example.NET.", "127.0.0.1"),
            ("mysql:3306", "127.0.0.1:3306"),
            ("my_db:3306", "127.0.0.1:3306"),
            ("node.survival:25565", "127.0.0.1:25565"),
            ("2001:db8::5", "::1"),
            ("fe80::1%eth0", "::1"),
            ("[2001:db8::5]:25565", "[::1]:25565"),
            ("https://api.example.net/v1?key=abc", "https://127.0.0.1"),
            ("http://web:8080/", "http://127.0.0.1:8080"),
            ("ws://[2001:db8::5]:80/x", "ws://[::1]:80"),
            (
                "10.0.0.5:6379,10.0.0.6:6379",
                "127.0.0.1:6379,127.0.0.1:6379",
            ),
            ("a.example.net; b.example.net", "127.0.0.1; 127.0.0.1"),
            (
                "[10.0.0.5:6379, 'b.example.net', x]",
                "[127.0.0.1:6379, '127.0.0.1', x]",
            ),
        ] {
            assert_eq!(replaced("anything", "", value), expected);
        }
    }

    #[test]
    fn ordinary_values_are_left_alone() {
        for value in [
            "",
            "1.21.1",
            "1.5",
            "minecraft:stone",
            "minecraft:wool:14",
            "minecraft:1",
            "12:30",
            "12:30:15",
            "00:11:22:33:44:55",
            "block.id",
            "commands.home",
            "config.yml",
            "world.zip",
            "com.example.mod.Main",
            "0.0.0.0:25577",
            "127.0.0.1:30066",
            "localhost",
            "[::1]:25565",
            "::",
            "255.255.255.0",
            "10.0.0.0/8",
            "user@example.net",
            "Join us on play.example.net!",
            "play.example.net is great",
            "https://modrinth.com/mod/create",
            "https://api.github.com/x",
            "https://{host}/x",
            "file:///srv/data",
            "[a, b]",
            "[]",
            "[",
        ] {
            assert_eq!(replaced("anything", "", value), value);
        }
        assert_eq!(replaced("mod-version", "", "6.0.0.1"), "6.0.0.1");
        assert_eq!(
            replaced("$schema", "", "https://a.example.net/x"),
            "https://a.example.net/x"
        );
    }

    #[test]
    fn names_of_settings_help_with_unclear_values() {
        for (key, parent) in [
            ("host", ""),
            ("ip", ""),
            ("server-ip", ""),
            ("serverIp", ""),
            ("lobby", "servers"),
            ("", "redis-hosts"),
        ] {
            assert_eq!(replaced(key, parent, "lobby.survival"), "127.0.0.1");
            assert_eq!(replaced(key, parent, "lobby:80"), "127.0.0.1:80");
            assert_eq!(replaced(key, parent, "default"), "default");
        }
        for key in ["tooltip", "ship", "motd"] {
            assert_eq!(replaced(key, "", "lobby.survival"), "lobby.survival");
        }
    }

    #[test]
    fn listening_addresses_stay_reachable() {
        assert_eq!(replaced("bind", "", "10.0.0.5:25577"), "0.0.0.0:25577");
        assert_eq!(replaced("listen-address", "", "2001:db8::5"), "::");

        let context = Context {
            path: "server.properties",
            key: "server-ip",
            parent: "",
        };
        assert_eq!(find(context, "10.0.0.5")[0].1.replacement, "");
    }

    #[test]
    fn nothing_secret_is_shown() {
        for value in [
            "https://hooks.example.net/hunter2?token=hunter2#hunter2",
            "https://hunter2@example.net/x",
            "https://root:hunter2@github.com/x",
            "https://root:hunter2@localhost:81/x",
        ] {
            let context = Context {
                path: "a.yml",
                key: "x",
                parent: "",
            };
            let found = find(context, value);
            assert_eq!(found.len(), 1, "{value}");
            assert!(!format!("{:?}", found[0].1).contains("hunter2"), "{value}");
            assert_eq!(found[0].1.has_credentials, value.contains('@'));
        }
    }
}
