//! Deployment egress allowlist.
//!
//! Dagger's public API cannot disable the network on one exec. v1 drops
//! unexpected destinations on the host firewall (decision D4) and refuses a
//! request whose host list is outside that allowlist. A blocked host is
//! logged as `security_denied`.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr};

use super::SandboxError;
use super::request::NetworkPolicy;

/// Hosts the reference deployment may open connections to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressAllowlist {
    exact: BTreeSet<String>,
    suffixes: Vec<String>,
}

impl EgressAllowlist {
    /// `hosts` are exact names (`crates.io`) or `*.example.com` suffixes.
    #[must_use]
    pub fn new(hosts: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut exact = BTreeSet::new();
        let mut suffixes = Vec::new();
        for host in hosts {
            let host = host
                .as_ref()
                .trim()
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if host.is_empty() || host.starts_with('#') {
                continue;
            }
            if let Some(rest) = host.strip_prefix("*.") {
                if !rest.is_empty() {
                    suffixes.push(format!(".{rest}"));
                }
            } else if let Some(normalized) = normalize_host(&host) {
                exact.insert(normalized);
            }
        }
        suffixes.sort();
        suffixes.dedup();
        Self { exact, suffixes }
    }

    /// Parse a line-oriented allowlist. `#` comments and blank lines are ignored.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let hosts = text.lines().filter_map(|line| {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                None
            } else {
                Some(line.to_owned())
            }
        });
        Self::new(hosts)
    }

    /// Registries a first dependency install needs. Private GitHub API hosts
    /// are intentionally absent: the sandbox has no GitHub token.
    #[must_use]
    pub fn reference() -> Self {
        Self::new([
            "crates.io",
            "static.crates.io",
            "index.crates.io",
            "registry.npmjs.org",
            "registry.yarnpkg.org",
            "pypi.org",
            "files.pythonhosted.org",
            "proxy.golang.org",
            "sum.golang.org",
            "github.com",
            "codeload.github.com",
            "objects.githubusercontent.com",
            "*.docker.io",
            "production.cloudflare.docker.com",
        ])
    }

    /// Exact hosts, then suffix patterns, in order.
    #[must_use]
    pub fn entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = self.exact.iter().cloned().collect();
        for suffix in &self.suffixes {
            entries.push(format!("*{suffix}"));
        }
        entries
    }

    /// True when `host` is an exact entry or matches a `*.` suffix.
    #[must_use]
    pub fn permits(&self, host: &str) -> bool {
        let Some(host) = normalize_host(host) else {
            return false;
        };
        if self.exact.contains(&host) {
            return true;
        }
        self.suffixes
            .iter()
            .any(|suffix| host.ends_with(suffix.as_str()) && host.len() > suffix.len())
    }

    /// Allow `host`, or log `security_denied` and refuse it.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::SecurityDenied`] when the host is blocked.
    pub fn check(&self, host: &str) -> Result<(), SandboxError> {
        if self.permits(host) {
            return Ok(());
        }
        let shown = normalize_host(host).unwrap_or_else(|| host.trim().to_owned());
        deny(shown)
    }
}

/// Check every host on a request against the deployment allowlist.
///
/// [`NetworkPolicy::Denied`] names no hosts, so it passes this check. The
/// firewall still drops destinations that are not on the allowlist.
///
/// # Errors
///
/// Returns [`SandboxError::SecurityDenied`] for a host outside the list, and
/// [`SandboxError::CommandRejected`] for an empty allowlist request.
pub fn authorize_network(
    allowlist: &EgressAllowlist,
    policy: &NetworkPolicy,
) -> Result<(), SandboxError> {
    match policy {
        NetworkPolicy::Denied => Ok(()),
        NetworkPolicy::Allowlist(hosts) if hosts.is_empty() => Err(SandboxError::CommandRejected {
            reason: "network allowlist is empty".to_owned(),
        }),
        NetworkPolicy::Allowlist(hosts) => {
            for host in hosts {
                allowlist.check(host)?;
            }
            Ok(())
        }
    }
}

fn deny(host: String) -> Result<(), SandboxError> {
    tracing::warn!(
        target: "factory_sandbox::egress",
        security_denied = true,
        host = %host,
        "security_denied"
    );
    Err(SandboxError::SecurityDenied { host })
}

fn normalize_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host.contains('/')
        || host.contains(' ')
        || host.contains('@')
        || host.contains('\\')
    {
        return None;
    }
    let host = match host.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => name,
        Some(_) => return None,
        None => host.as_str(),
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    Some(host.to_owned())
}

/// nftables rules for the reference host.
///
/// Established flows and loopback stay open. DNS is open so the listed
/// addresses can be resolved; everything else is logged with the prefix
/// `security_denied` and dropped. Single-tenant v1 accepts DNS as the
/// resolver hole (decision D1, D4).
#[must_use]
pub fn render_nftables(ipv4: &[Ipv4Addr], ipv6: &[Ipv6Addr]) -> String {
    let mut rules = String::from(
        "table inet factory_egress {\n\
         \tchain output {\n\
         \t\ttype filter hook output priority 0; policy drop;\n\
         \t\tct state established,related accept\n\
         \t\toif \"lo\" accept\n\
         \t\tudp dport 53 accept\n\
         \t\ttcp dport 53 accept\n",
    );
    if !ipv4.is_empty() {
        rules.push_str("\t\tip daddr { ");
        rules.push_str(&join_addrs(ipv4));
        rules.push_str(" } accept\n");
    }
    if !ipv6.is_empty() {
        rules.push_str("\t\tip6 daddr { ");
        rules.push_str(&join_addrs(ipv6));
        rules.push_str(" } accept\n");
    }
    rules.push_str("\t\tlog prefix \"security_denied \" counter drop\n\t}\n}\n");
    rules
}

fn join_addrs<T: std::fmt::Display>(addrs: &[T]) -> String {
    addrs
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::Mutex;

    use super::*;

    struct Capture(Mutex<Vec<String>>);

    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = Visitor(String::new());
            event.record(&mut visitor);
            self.0.lock().expect("log").push(visitor.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    struct Visitor(String);

    impl tracing::field::Visit for Visitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(field.name());
            self.0.push('=');
            self.0.push_str(&format!("{value:?}"));
            self.0.push(';');
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push_str(field.name());
            self.0.push('=');
            self.0.push_str(value);
            self.0.push(';');
        }
        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            self.0.push_str(field.name());
            self.0.push('=');
            self.0.push_str(&value.to_string());
            self.0.push(';');
        }
    }

    #[test]
    fn a_blocked_host_is_logged_as_security_denied() {
        let allow = EgressAllowlist::reference();
        allow.check("crates.io").expect("registry");
        allow.check("static.crates.io").expect("static");
        allow.check("registry-1.docker.io").expect("suffix");
        assert!(!allow.permits("evil.example"));
        assert!(!allow.permits("1.1.1.1"));
        assert!(!allow.permits("https://crates.io/api"));
        let capture = Capture(Mutex::new(Vec::new()));
        let error = tracing::subscriber::with_default(capture, || {
            allow.check("evil.example").expect_err("blocked")
        });
        assert_eq!(error.code(), "security_denied");
        assert!(error.to_string().contains("security_denied"));
        let request = NetworkPolicy::Allowlist(vec!["evil.example".to_owned()]);
        let events = std::sync::Arc::new(Mutex::new(Vec::new()));
        let shared = std::sync::Arc::clone(&events);
        struct Shared(std::sync::Arc<Mutex<Vec<String>>>);
        impl tracing::Subscriber for Shared {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, event: &tracing::Event<'_>) {
                let mut visitor = Visitor(String::new());
                event.record(&mut visitor);
                self.0.lock().expect("log").push(visitor.0);
            }
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }
        let blocked = tracing::subscriber::with_default(Shared(shared), || {
            authorize_network(&allow, &request).expect_err("request host")
        });
        assert_eq!(blocked.code(), "security_denied");
        let logged = events.lock().expect("log");
        assert!(
            logged
                .iter()
                .any(|line| line.contains("security_denied") && line.contains("evil.example")),
            "{logged:?}"
        );
        authorize_network(&allow, &NetworkPolicy::Denied).expect("no hosts requested");
        authorize_network(
            &allow,
            &NetworkPolicy::Allowlist(vec!["pypi.org".to_owned()]),
        )
        .expect("pypi");
    }

    #[test]
    fn nftables_rules_drop_and_log_security_denied() {
        let rules = render_nftables(&[Ipv4Addr::new(1, 2, 3, 4)], &[Ipv6Addr::LOCALHOST]);
        assert!(rules.contains("policy drop"), "{rules}");
        assert!(rules.contains("log prefix \"security_denied \""), "{rules}");
        assert!(rules.contains("1.2.3.4"), "{rules}");
        assert!(rules.contains("::1"), "{rules}");
        assert!(rules.contains("udp dport 53 accept"), "{rules}");
    }

    #[test]
    fn the_reference_file_matches_the_allowlist() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/dagger/allowlist.txt");
        let text = std::fs::read_to_string(&path).expect("allowlist file");
        assert_eq!(EgressAllowlist::parse(&text), EgressAllowlist::reference());
        let engine = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/dagger/engine.json"),
        )
        .expect("engine.json");
        let value: serde_json::Value = serde_json::from_str(&engine).expect("json");
        assert_eq!(value["security"]["insecureRootCapabilities"], false);
        let nft = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/dagger/egress.nft"),
        )
        .expect("nft template");
        assert!(nft.contains("security_denied"), "{nft}");
        assert!(nft.contains("policy drop"), "{nft}");
    }
}
