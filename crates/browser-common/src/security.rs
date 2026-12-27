//! Security, resource classification and memory-trim types.

use serde::{Deserialize, Serialize};

/// Transport security classification for a loaded document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SecurityState {
    /// HTTPS with a valid certificate chain.
    Secure,
    /// Plain HTTP or a failed/insecure connection.
    Insecure,
    /// Localhost, loopback or RFC 1918 private-network resource.
    Local,
    /// Internal `about:` page.
    Internal,
}

/// Level of memory trimming requested for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MemoryTrimLevel {
    /// Drop decoded images, tiles and frame buffers; keep DOM/style/layout.
    Warm,
    /// Full suspension: snapshot the tab and drop everything else.
    Cold,
}

/// Kind of subresource for blocker decisions and cache policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResourceType {
    Document,
    /// Nested browsing context document (`<frame>` / `<iframe>`).
    Frame,
    Stylesheet,
    Script,
    Image,
    Font,
    Xhr,
    Other,
}

/// Sandbox restrictions for a frame browsing context (`<iframe sandbox>`).
///
/// The stored bits represent capabilities *allowed* by the `sandbox`
/// attribute; an empty value ([`SandboxFlags::NONE`]) applies every
/// restriction. Absence of the attribute is represented by `None` at the
/// call site, not by this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SandboxFlags(u8);

impl SandboxFlags {
    /// No capabilities are allowed (the `sandbox=""` attribute).
    pub const NONE: Self = Self(0);
    /// `allow-scripts`.
    pub const ALLOW_SCRIPTS: Self = Self(1 << 0);
    /// `allow-same-origin`.
    pub const ALLOW_SAME_ORIGIN: Self = Self(1 << 1);
    /// `allow-forms`.
    pub const ALLOW_FORMS: Self = Self(1 << 2);
    /// `allow-top-navigation-by-user-activation`.
    pub const ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION: Self = Self(1 << 3);
    /// All recognized capability bits.
    pub const ALL: Self = Self(
        Self::ALLOW_SCRIPTS.0
            | Self::ALLOW_SAME_ORIGIN.0
            | Self::ALLOW_FORMS.0
            | Self::ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION.0,
    );

    /// Raw bit representation.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Construct from raw bits, dropping unknown bits.
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// Parse an `iframe` `sandbox` attribute value.
    ///
    /// Tokens are ASCII case-insensitive and whitespace-separated. Unknown
    /// tokens are ignored; an empty attribute yields [`Self::NONE`].
    pub fn from_attribute(value: &str) -> Self {
        let mut flags = Self::NONE;
        for token in value.split_ascii_whitespace() {
            flags = flags.union(match token.to_ascii_lowercase().as_str() {
                "allow-scripts" => Self::ALLOW_SCRIPTS,
                "allow-same-origin" => Self::ALLOW_SAME_ORIGIN,
                "allow-forms" => Self::ALLOW_FORMS,
                "allow-top-navigation-by-user-activation" => {
                    Self::ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION
                }
                _ => continue,
            });
        }
        flags
    }

    /// Whether every flag in `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Whether no capability is allowed.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Combine two flag sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether scripts may run in the sandboxed frame.
    pub const fn allows_scripts(self) -> bool {
        self.contains(Self::ALLOW_SCRIPTS)
    }

    /// Whether the frame keeps its normal origin instead of an opaque origin.
    pub const fn allows_same_origin(self) -> bool {
        self.contains(Self::ALLOW_SAME_ORIGIN)
    }

    /// Whether forms may be submitted from the sandboxed frame.
    pub const fn allows_forms(self) -> bool {
        self.contains(Self::ALLOW_FORMS)
    }

    /// Whether user-activated navigation of the top-level browsing context is
    /// permitted.
    pub const fn allows_top_navigation_by_user_activation(self) -> bool {
        self.contains(Self::ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION)
    }
}

impl std::ops::BitOr for SandboxFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for SandboxFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        *self = self.union(rhs);
    }
}

impl std::ops::BitAnd for SandboxFlags {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_flags_parse_attribute_tokens() {
        assert_eq!(SandboxFlags::from_attribute(""), SandboxFlags::NONE);
        assert!(SandboxFlags::from_attribute("   ").is_empty());
        assert!(!SandboxFlags::from_attribute("").allows_scripts());
        assert!(!SandboxFlags::from_attribute("").allows_same_origin());
        assert!(!SandboxFlags::from_attribute("").allows_forms());
        assert!(!SandboxFlags::from_attribute("").allows_top_navigation_by_user_activation());

        let flags = SandboxFlags::from_attribute(
            "allow-scripts allow-same-origin allow-forms allow-top-navigation-by-user-activation",
        );
        assert!(flags.allows_scripts());
        assert!(flags.allows_same_origin());
        assert!(flags.allows_forms());
        assert!(flags.allows_top_navigation_by_user_activation());
        assert_eq!(flags, SandboxFlags::ALL);

        // Case-insensitive, whitespace-separated, unknown tokens ignored.
        let partial = SandboxFlags::from_attribute("  ALLOW-FORMS unknown-token\tAllow-Scripts  ");
        assert!(partial.allows_forms());
        assert!(partial.allows_scripts());
        assert!(!partial.allows_same_origin());
        assert!(!partial.allows_top_navigation_by_user_activation());
        assert_eq!(
            partial,
            SandboxFlags::ALLOW_SCRIPTS | SandboxFlags::ALLOW_FORMS
        );

        assert_eq!(SandboxFlags::from_attribute("bogus"), SandboxFlags::NONE);
        assert_eq!(
            SandboxFlags::from_bits(0xff),
            SandboxFlags::ALL,
            "unknown bits are dropped"
        );
        assert_eq!(
            SandboxFlags::ALLOW_SCRIPTS.bits() | SandboxFlags::ALLOW_FORMS.bits(),
            (SandboxFlags::ALLOW_SCRIPTS | SandboxFlags::ALLOW_FORMS).bits()
        );
    }

    #[test]
    fn sandbox_flags_serde_roundtrip() {
        let flags = SandboxFlags::ALLOW_SAME_ORIGIN | SandboxFlags::ALLOW_FORMS;
        let json = serde_json::to_string(&flags).unwrap();
        let decoded: SandboxFlags = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, flags);
        assert!(decoded.allows_same_origin());
        assert!(decoded.allows_forms());
        assert!(!decoded.allows_scripts());
        assert_eq!(
            serde_json::from_str::<SandboxFlags>("0").unwrap(),
            SandboxFlags::NONE
        );
    }
}
