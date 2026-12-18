//! Post-deploy verification recipe execution in the target repo/staging copy.

use std::path::Path;

use escape_types::VerificationRecipe;
use tokio_util::sync::CancellationToken;

use super::paths::recipe_cwd;
use super::process::run_shell;

/// Runs every post-deploy verification recipe sequentially; first failure
/// returns a reason naming the recipe and its exit/timeout message.
pub(super) async fn run_post_deploy_verification(
    recipes: &[VerificationRecipe],
    repo_root: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    for recipe in recipes {
        let cwd = recipe_cwd(repo_root, recipe.cwd.as_deref())
            .map_err(|error| format!("verification recipe `{}`: {error}", recipe.id))?;
        let timeout_ms = recipe.timeout_ms_or_default();
        run_shell(
            &recipe.command,
            &cwd,
            recipe.env.as_ref(),
            timeout_ms,
            cancel,
        )
        .await
        .map_err(|error| format!("verification recipe `{}` failed: {error}", recipe.id))?;
    }
    Ok(())
}
