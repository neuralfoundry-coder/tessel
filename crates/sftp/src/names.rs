//! Checks of names before they are used on either side.

/// Why a name from the server cannot become a file on this PC, or `None` if it can.
///
/// Windows gives some names a meaning of their own: `a:b` writes to a hidden stream of `a`,
/// `NUL` is a device in every folder, and trailing dots and spaces are dropped.
pub fn problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Some("파일 이름이 아닙니다");
    }
    if name.contains(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c)) {
        return Some("Windows에서 쓸 수 없는 글자가 있습니다");
    }
    if name.ends_with(['.', ' ']) {
        return Some("Windows에서는 이름이 점이나 공백으로 끝날 수 없습니다");
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|device| {
        upper.strip_prefix(device).is_some_and(|rest| {
            let mut chars = rest.chars();
            let digit = chars.next().is_some_and(|c| "123456789¹²³".contains(c));
            digit && chars.next().is_none()
        })
    });
    if numbered || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&upper.as_str()) {
        return Some("Windows가 장치 이름으로 쓰는 이름입니다");
    }
    None
}

/// Whether the user may create this name on the server.
pub fn remote_problem(name: &str) -> Option<&'static str> {
    let bad = name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']);
    bad.then_some("쓸 수 없는 이름입니다")
}

/// `file (2).txt` for `file.txt`, and so on.
pub fn numbered(name: &str, number: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem} ({number}).{extension}"),
        _ => format!("{name} ({number})"),
    }
}

/// Splits `user@host:port` and refuses what an SSH client could take for an option.
pub fn target(text: &str) -> Result<(String, Option<u16>), &'static str> {
    let text = text.trim();
    let (user, host) = match text.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, text),
    };
    let (host, port) = if let Some(rest) = host.strip_prefix('[') {
        // An IPv6 address with a port.
        let (host, port) = rest.split_once(']').ok_or("`]`가 없습니다")?;
        (host, port.strip_prefix(':'))
    } else if host.matches(':').count() == 1 {
        let (host, port) = host.split_once(':').unwrap_or((host, ""));
        (host, Some(port))
    } else {
        (host, None)
    };
    let port = match port.map(str::parse) {
        None => None,
        Some(Ok(port)) if port > 0 => Some(port),
        Some(_) => return Err("포트는 1부터 65535까지의 숫자입니다"),
    };
    let allowed = |s: &str, more: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.chars().all(|c| c.is_alphanumeric() || more.contains(c))
    };
    if !allowed(host, "._-:%") {
        return Err("서버 이름을 확인하세요");
    }
    if !user.is_none_or(|user| allowed(user, "._-+@\\")) {
        return Err("사용자 이름을 확인하세요");
    }
    Ok((
        user.map_or_else(|| host.to_owned(), |user| format!("{user}@{host}")),
        port,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangerous_names_are_refused() {
        for name in [
            "", ".", "..", "../x", r"..\x", r"C:\x", "a:b", "a/b", "NUL", "nul.txt", "Con", "com1",
            "LPT9.log", "COM¹", "aux .txt", "a.", "a ", "a\nb", "a*", "conin$",
        ] {
            assert!(problem(name).is_some(), "{name:?}");
        }
        for name in [
            "a",
            "한글 이름.txt",
            ".bashrc",
            "a..b",
            "console",
            "com",
            "com10",
            "COM0",
            "nullable",
        ] {
            assert_eq!(problem(name), None, "{name:?}");
        }
    }

    #[test]
    fn numbers_go_before_the_extension() {
        assert_eq!(numbered("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(numbered(".bashrc", 2), ".bashrc (2)");
        assert_eq!(numbered("a", 3), "a (3)");
    }

    #[test]
    fn targets_cannot_be_options() {
        let ok = |text: &str| target(text).unwrap();
        assert_eq!(ok("host"), ("host".into(), None));
        assert_eq!(ok(" me@host:2222 "), ("me@host".into(), Some(2222)));
        assert_eq!(ok("me@[::1]:22"), ("me@::1".into(), Some(22)));
        assert_eq!(ok("fe80::1%eth0"), ("fe80::1%eth0".into(), None));
        for text in [
            "",
            "-oProxyCommand=calc",
            "me@-oX",
            "-lroot@host",
            "a b",
            "a;b",
            "a$(b)",
            "a`b`",
            "a\"b",
            "host:0",
            "host:x",
            "host:70000",
            "@host",
            "[::1",
        ] {
            assert!(target(text).is_err(), "{text:?}");
        }
    }
}
