//! `Set-Cookie` builder with safe defaults (`Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`).

use std::time::Duration;

use steelwake_core::{AppError, Result, codes};

/// `SameSite` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    /// Never sent cross-site.
    Strict,
    /// Sent on top-level cross-site navigations (default).
    Lax,
    /// Sent everywhere; requires `Secure`.
    None,
}

/// A cookie to set. Build it, then `.header_value()`.
#[derive(Debug, Clone)]
pub struct SetCookie {
    name: String,
    value: String,
    max_age: Option<Duration>,
    path: String,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
}

pub(crate) fn valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn valid_cookie_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b',' | b';' | b'\\'))
}

impl SetCookie {
    /// A session-style cookie with the safe defaults.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            max_age: None,
            path: "/".to_owned(),
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
        }
    }

    /// Lifetime (`Max-Age`).
    #[must_use]
    pub fn max_age(mut self, max_age: Duration) -> Self {
        self.max_age = Some(max_age);
        self
    }

    /// `Path` attribute.
    #[must_use]
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    /// `SameSite` attribute.
    #[must_use]
    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.same_site = same_site;
        self
    }

    /// Drops `Secure` (plain-HTTP local development only).
    #[must_use]
    pub fn insecure_for_local_development(mut self) -> Self {
        self.secure = false;
        self
    }

    /// Makes the cookie readable by scripts (default is `HttpOnly`).
    #[must_use]
    pub fn script_readable(mut self) -> Self {
        self.http_only = false;
        self
    }

    /// The `Set-Cookie` header value.
    ///
    /// # Errors
    /// `SWK-E004` for an invalid name, value or path, for `__Host-`/`__Secure-` names without `Secure`
    /// (a `__Host-` cookie also needs `Path=/`), or `SameSite=None` without `Secure`.
    pub fn header_value(&self) -> Result<http::HeaderValue> {
        let bad = |message: &'static str| AppError::from_code(&codes::INVALID_CONFIG, message);
        if !valid_cookie_name(&self.name) || !valid_cookie_value(&self.value) {
            return Err(bad(
                "the cookie name or value contains forbidden characters",
            ));
        }
        if !self.path.starts_with('/')
            || self
                .path
                .bytes()
                .any(|b| !b.is_ascii_graphic() || b == b';')
        {
            return Err(bad("the cookie path is invalid"));
        }
        if self.same_site == SameSite::None && !self.secure {
            return Err(bad("SameSite=None requires Secure"));
        }
        if (self.name.starts_with("__Host-") || self.name.starts_with("__Secure-")) && !self.secure
        {
            return Err(bad("__Host-/__Secure- cookies require Secure"));
        }
        if self.name.starts_with("__Host-") && self.path != "/" {
            return Err(bad("__Host- cookies require Path=/"));
        }
        let mut text = format!("{}={}; Path={}", self.name, self.value, self.path);
        if let Some(age) = self.max_age {
            text.push_str(&format!("; Max-Age={}", age.as_secs()));
        }
        if self.secure {
            text.push_str("; Secure");
        }
        if self.http_only {
            text.push_str("; HttpOnly");
        }
        text.push_str(match self.same_site {
            SameSite::Strict => "; SameSite=Strict",
            SameSite::Lax => "; SameSite=Lax",
            SameSite::None => "; SameSite=None",
        });
        http::HeaderValue::from_str(&text)
            .map_err(|_| bad("the cookie is not a valid header value"))
    }
}
