//! Antigravity OAuth authorization URL validation, callback handling, error
//! mapping, and headless `agy acp --login` process management.

mod authorization;
mod callback;
mod errors;
mod login_process;

pub use authorization::{
    LoginRedirectKind, PendingOAuthAuthorization, parse_authorization_url, validate_callback_url,
};
pub use callback::{forward_loopback_callback, validate_login_code_response};
pub use errors::{friendly_auth_error, is_sign_in_required_rpc};
pub use login_process::CodeLoginProcess;
