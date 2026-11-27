//! Functions that work out where to download something from.

use serde_json::Value as Json;

use crate::error::{Error, Result};
use crate::functions::{Args, Context};
use crate::net::encode_component;
use crate::script::value::Value;

pub(super) fn github(_: &mut Context, args: &Args) -> Result<Value> {
    let (owner, repository) = (args.string(0)?, args.string(1)?);
    let reference = args.optional_string(2)?.unwrap_or_else(|| "master".into());
    Ok(Value::Str(format!("https://github.com/{owner}/{repository}/archive/{reference}.zip")))
}

fn json(ctx: &mut Context, url: &str) -> Result<Json> {
    let body = ctx.net.get(url)?;
    serde_json::from_slice(&body).map_err(|e| Error::msg(format!("{url} did not answer with JSON: {e}")))
}

pub(super) fn github_latest_release_asset(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (owner, repository, pattern) = (args.string(0)?, args.string(1)?, args.string(2)?);
    if !ctx.online {
        // An offline dry run cannot know the release; keep the shape of a real URL.
        return Ok(Value::Str(format!("https://github.com/{owner}/{repository}/releases/latest/download/{pattern}")));
    }

    // A script asks for many assets of the same release; list it once.
    let key = format!("{owner}/{repository}");
    if !ctx.releases.contains_key(&key) {
        let url =
            format!("https://api.github.com/repos/{}/{}/releases?per_page=100", encode_component(&owner), encode_component(&repository));
        let listing = json(ctx, &url)?;
        ctx.releases.insert(key.clone(), listing);
    }
    let releases = ctx.releases[&key].as_array().map(Vec::as_slice).unwrap_or_default();

    // "Latest" is the most recently created release, pre-releases included,
    // as in the original tool. ISO 8601 timestamps sort as text.
    let latest = releases
        .iter()
        .max_by_key(|release| release["created_at"].as_str().unwrap_or_default().to_string())
        .ok_or_else(|| Error::msg(format!("{key} has no releases")))?;
    let names: Vec<&str> =
        latest["assets"].as_array().map(|assets| assets.iter().filter_map(|asset| asset["name"].as_str()).collect()).unwrap_or_default();

    // The name is a regular expression matched anywhere in the asset name.
    // Text that is not a valid expression is compared as a plain name.
    let matcher = regex_lite::Regex::new(&pattern).ok();
    let matches = |name: &str| match &matcher {
        Some(regex) => regex.is_match(name),
        None => name.eq_ignore_ascii_case(&pattern),
    };
    let index = names.iter().position(|name| matches(name)).ok_or_else(|| {
        Error::msg(format!(
            "no asset matching '{pattern}' in release '{}' of {key}; it has: {}",
            latest["tag_name"].as_str().unwrap_or("?"),
            if names.is_empty() { "no assets".to_string() } else { names.join(", ") }
        ))
    })?;
    let wanted = names[index];
    latest["assets"]
        .as_array()
        .and_then(|assets| assets.iter().find(|asset| asset["name"].as_str() == Some(wanted)))
        .and_then(|asset| asset["browser_download_url"].as_str())
        .map(|url| Value::Str(url.to_string()))
        .ok_or_else(|| Error::msg(format!("asset '{wanted}' of {key} has no download URL")))
}

pub(super) fn azure_devops_artifact(ctx: &mut Context, args: &Args) -> Result<Value> {
    let (organization, project, artifact) = (args.string(0)?, args.string(1)?, args.string(3)?);
    let definition = args.integer(2)?;
    let base = format!("https://dev.azure.com/{}/{}/_apis/build/builds", encode_component(&organization), encode_component(&project));
    let artifact_query = format!("artifactName={}&api-version=5.0", encode_component(&artifact));
    if !ctx.online {
        return Ok(Value::Str(format!("{base}/latest/artifacts?{artifact_query}&%24format=zip")));
    }

    let builds = json(ctx, &format!("{base}?definitions={definition}&api-version=5.0"))?;
    let builds = builds["value"].as_array().cloned().unwrap_or_default();
    let id = |build: &Json| build["id"].as_i64().unwrap_or(0);
    // The original takes the newest build whatever its result. A failed build
    // has no artifact to offer, so prefer the newest that succeeded.
    let newest = builds
        .iter()
        .filter(|build| build["result"].as_str() == Some("succeeded"))
        .max_by_key(|build| id(build))
        .or_else(|| builds.iter().max_by_key(|build| id(build)))
        .ok_or_else(|| Error::msg(format!("pipeline {definition} of {organization}/{project} has no builds")))?;

    let details = json(ctx, &format!("{base}/{}/artifacts?{artifact_query}", id(newest)))?;
    details["resource"]["downloadUrl"]
        .as_str()
        .map(|url| Value::Str(url.to_string()))
        .ok_or_else(|| Error::msg(format!("build {} of {organization}/{project} has no artifact named '{artifact}'", id(newest))))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::functions::context::testing::{Harness, harness};
    use crate::functions::{Mode, Runner};
    use crate::script::interp::Host;
    use crate::script::value::Value;

    const RELEASES: &str = r#"[
        {"tag_name": "v1", "created_at": "2021-01-01T00:00:00Z", "assets": [
            {"name": "Changelog.zip", "browser_download_url": "https://example.org/v1/Changelog.zip"}]},
        {"tag_name": "v3-rc", "created_at": "2025-02-01T10:00:00Z", "assets": [
            {"name": "OEM.SOC_QC899X.MMO_MINIMAL.zip", "browser_download_url": "https://example.org/v3/minimal.zip"},
            {"name": "OEM.SOC_QC899X.MMO.zip", "browser_download_url": "https://example.org/v3/mmo.zip"},
            {"name": "RPi4_UEFI_Firmware_v1.54.zip", "browser_download_url": "https://example.org/v3/fw.zip"}]},
        {"tag_name": "v2", "created_at": "2023-06-01T00:00:00Z", "assets": []}
    ]"#;
    const LISTING: &str = "https://api.github.com/repos/WOA-Project/Lumia-Drivers/releases?per_page=100";

    fn online() -> Harness {
        let builds =
            r#"{"value": [{"id": 28, "result": "succeeded"}, {"id": 174, "result": "succeeded"}, {"id": 180, "result": "failed"}]}"#;
        let artifact = r#"{"resource": {"downloadUrl": "https://dev.azure.com/LumiaWOA/x/_apis/build/builds/174/artifacts?artifactName=UEFI%20Loader&%24format=zip"}}"#;
        harness(
            Mode::DryRun,
            Path::new("."),
            vec![],
            vec![],
            vec![
                (LISTING, RELEASES.as_bytes().to_vec()),
                ("https://dev.azure.com/LumiaWOA/Boot%20Shim/_apis/build/builds?definitions=3&api-version=5.0", builds.as_bytes().to_vec()),
                (
                    "https://dev.azure.com/LumiaWOA/Boot%20Shim/_apis/build/builds/174/artifacts?artifactName=UEFI%20Loader&api-version=5.0",
                    artifact.as_bytes().to_vec(),
                ),
            ],
        )
    }

    fn call(h: &mut Harness, name: &str, args: &[&str]) -> crate::error::Result<Value> {
        let args = args.iter().map(|a| a.parse::<i64>().map_or_else(|_| Value::Str(a.to_string()), Value::Int)).collect();
        Runner { ctx: &mut h.ctx }.call(name, args, Default::default())
    }

    fn url(h: &mut Harness, name: &str, args: &[&str]) -> String {
        call(h, name, args).unwrap().to_string()
    }

    #[test]
    fn source_archive_urls() {
        let mut h = online();
        assert_eq!(
            url(&mut h, "GitHub", &["WOA-Project", "Deployment-Feed"]),
            "https://github.com/WOA-Project/Deployment-Feed/archive/master.zip"
        );
        assert_eq!(url(&mut h, "GitHub", &["a", "b", "d4335ad"]), "https://github.com/a/b/archive/d4335ad.zip");
    }

    #[test]
    fn the_newest_release_is_used_and_listed_once() {
        let mut h = online();
        let repo = ["WOA-Project", "Lumia-Drivers"];
        // The pattern is a regular expression: '.' matches any character, and
        // the first matching asset wins, so the exact name must not pick MINIMAL.
        assert_eq!(
            url(&mut h, "GitHubLatestReleaseAsset", &[repo[0], repo[1], "OEM.SOC_QC899X.MMO.zip"]),
            "https://example.org/v3/mmo.zip"
        );
        assert_eq!(url(&mut h, "GitHubLatestReleaseAsset", &[repo[0], repo[1], "RPi4_UEFI_Firmware.*"]), "https://example.org/v3/fw.zip");
        assert_eq!(h.lines(), [format!("get: {LISTING}")]);

        let missing = call(&mut h, "GitHubLatestReleaseAsset", &[repo[0], repo[1], "Changelog.zip"]).unwrap_err().to_string();
        assert!(missing.contains("release 'v3-rc'") && missing.contains("RPi4_UEFI_Firmware_v1.54.zip"), "{missing}");
    }

    #[test]
    fn an_offline_dry_run_makes_no_requests() {
        let mut h = online();
        h.ctx.online = false;
        assert_eq!(
            url(&mut h, "GitHubLatestReleaseAsset", &["WOA-Project", "Lumia-Drivers", "Changelog.zip"]),
            "https://github.com/WOA-Project/Lumia-Drivers/releases/latest/download/Changelog.zip"
        );
        let artifact = url(&mut h, "AzureDevOpsArtifact", &["LumiaWOA", "Boot Shim", "3", "UEFI Loader"]);
        assert!(artifact.starts_with("https://dev.azure.com/LumiaWOA/Boot%20Shim/_apis/build/builds/latest/artifacts?"), "{artifact}");
        assert_eq!(h.lines(), Vec::<String>::new());
    }

    #[test]
    fn the_newest_successful_build_supplies_the_artifact() {
        let mut h = online();
        let artifact = url(&mut h, "AzureDevOpsArtifact", &["LumiaWOA", "Boot Shim", "3", "UEFI Loader"]);
        assert!(artifact.contains("/builds/174/artifacts"), "{artifact}");
        assert!(
            call(&mut h, "AzureDevOpsArtifact", &["LumiaWOA", "Boot Shim", "x", "UEFI Loader"])
                .unwrap_err()
                .to_string()
                .contains("argument 3 (definition)")
        );
    }
}
