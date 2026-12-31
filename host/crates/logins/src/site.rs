//! Which addresses a saved login may be typed into.

use url::{Host, Url};

/// A site as a login keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    /// The name it goes by: `shop.example`, or `localhost:8080` on this PC.
    pub name: String,
    /// The exact origins the password may be typed into.
    pub origins: Vec<String>,
    /// The hosts to put on the browser's list of sites chats may click on.
    pub hosts: Vec<String>,
}

const WHAT: &str = "Type the site's address, such as shop.example.";

/// Read what was typed: a host name or a page's address. `shop.example` (with or without `www.`)
/// means `https://shop.example` and `https://www.shop.example` and nothing else. Plain http is
/// taken only for this PC itself.
pub fn parse(raw: &str) -> Result<Site, String> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.len() > 2000
        || raw.contains(['@', '*', '\\'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WHAT.into());
    }
    let typed_scheme = raw.contains("://");
    let text = if typed_scheme {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let mut url = Url::parse(&text).map_err(|_| WHAT.to_owned())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WHAT.into());
    }
    let loopback = match url.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(a)) if a.is_loopback() && a.octets() == [127, 0, 0, 1] => true,
        Some(Host::Ipv6(a)) if a.is_loopback() => true,
        Some(_) => return Err("Use the site's name, not a number address.".into()),
        None => return Err(WHAT.into()),
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err("Only https sites can have a saved login.".into()),
    }
    let host = url.host_str().ok_or_else(|| WHAT.to_owned())?.to_owned();
    if loopback {
        if !typed_scheme {
            url.set_scheme("http").map_err(|()| WHAT.to_owned())?;
        }
        let name = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        let hosts = if host.starts_with('[') {
            Vec::new()
        } else {
            vec![host]
        };
        return Ok(Site {
            name,
            origins: vec![url.origin().ascii_serialization()],
            hosts,
        });
    }
    if url.port().is_some() {
        return Err("A saved login is for a site's usual https address, without a port.".into());
    }
    let base = host
        .strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(&host)
        .to_owned();
    let plain = base.len() <= 249
        && base.contains('.')
        && base.split('.').all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !plain {
        return Err(WHAT.into());
    }
    let hosts = vec![base.clone(), format!("www.{base}")];
    Ok(Site {
        origins: hosts.iter().map(|h| format!("https://{h}")).collect(),
        name: base,
        hosts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_allows_exactly_its_two_https_origins_or_this_pc() {
        let two = ["https://shop.example", "https://www.shop.example"];
        for typed in [
            "shop.example",
            " WWW.Shop.Example ",
            "https://www.shop.example/account/sign-in?x=1",
            "shop.example:443",
        ] {
            let s = parse(typed).unwrap();
            assert_eq!(
                (s.name.as_str(), &s.origins[..]),
                ("shop.example", &two.map(str::to_owned)[..]),
                "{typed}"
            );
            assert_eq!(s.hosts, ["shop.example", "www.shop.example"], "{typed}");
        }
        for (typed, origin) in [
            ("localhost:8765", "http://localhost:8765"),
            ("http://127.0.0.1:8765/form", "http://127.0.0.1:8765"),
            ("http://[::1]:9", "http://[::1]:9"),
            ("https://localhost", "https://localhost"),
        ] {
            assert_eq!(parse(typed).unwrap().origins, [origin], "{typed}");
        }
        for no in [
            "",
            "shop",
            "http://shop.example",
            "ftp://shop.example",
            "shop.example:8443",
            "*.shop.example",
            "me@shop.example",
            "https://me:pw@shop.example",
            "192.168.1.1",
            "127.0.0.2",
            "shop.example.",
            "shop .example",
            "https://",
        ] {
            assert!(parse(no).is_err(), "{no:?}");
        }
    }
}
