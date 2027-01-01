//! What the operating system decides for an agent's session (`docs/develop/standards/platform.md`).

/// Whether the opens of a session's shell steps are traced as on a Mac.
pub(crate) const TRACES_AS_MAC: bool = cfg!(target_os = "macos");

/// Whether a session can be given the keyring guard's own message bus.
pub(crate) const KEYRING_BUS: bool = cfg!(target_os = "linux");

/// Whether a chat of an extension's agent keeps private files from it here, and so can start at all.
pub(crate) const EXTENSION_CHATS: bool = cfg!(target_os = "linux");

/// Whether a chat in a project can read it through a view that keeps private files back.
pub(crate) const CHAT_VIEW: bool = cfg!(target_os = "linux");

/// Why a profile of Antigravity CLI with a key of the wrong name cannot sign in.
pub(crate) const AGY_NO_SIGN_IN: &str = if cfg!(target_os = "macos") {
    "on a Mac, Antigravity CLI needs GEMINI_API_KEY in the env of this profile."
} else {
    "its key has a name that Antigravity CLI does not sign in with. Set GEMINI_API_KEY in the env of this profile."
};

/// The kernel's table of routes, which a probe in a box reads to see that it has no network (Linux).
#[cfg(test)]
pub(crate) const ROUTES: &str = "/proc/net/route";
