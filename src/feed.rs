//! The deployment feed: a folder of device scripts with a manifest,
//! published at <https://github.com/WOA-Project/Deployment-Feed>.

use std::path::{Path, PathBuf};

use crate::archive::Archive;
use crate::error::{Error, Result};
use crate::net::Net;

pub const FEED_OWNER: &str = "WOA-Project";
pub const FEED_REPOSITORY: &str = "Deployment-Feed";
pub const MANIFEST: &str = "Deployments.xml";

#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub code: String,
    pub name: String,
    pub deployments: Vec<Deployment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Deployment {
    pub title: String,
    pub description: String,
    /// Script path relative to the feed folder.
    pub script: PathBuf,
}

/// Where the feed is kept unless the user says otherwise.
pub fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("woa-deployer").join("Feed")
}

pub fn parse_manifest(xml: &str) -> Result<Vec<Device>> {
    let document = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}'))
        .map_err(|e| Error::msg(format!("{MANIFEST} is not valid XML: {e}")))?;
    // Element names are matched without their namespace, which names a .NET
    // assembly and has changed between versions of the original tool.
    let named = |node: roxmltree::Node, name: &str| node.is_element() && node.tag_name().name() == name;
    let text = |node: roxmltree::Node, name: &str| {
        node.children().find(|child| named(*child, name)).and_then(|child| child.text()).unwrap_or_default().trim().to_string()
    };

    let mut devices = Vec::new();
    for device in document.root_element().descendants().filter(|node| named(*node, "Device")) {
        let deployments = device
            .descendants()
            .filter(|node| named(*node, "Deployment"))
            .map(|deployment| Deployment {
                title: text(deployment, "Title"),
                description: text(deployment, "Description"),
                script: text(deployment, "ScriptPath").split(['\\', '/']).filter(|part| !part.is_empty()).collect(),
            })
            .filter(|deployment| !deployment.script.as_os_str().is_empty())
            .collect();
        let name = Some(text(device, "FriendlyName")).filter(|name| !name.is_empty()).unwrap_or_else(|| text(device, "Name"));
        devices.push(Device { code: text(device, "Code"), name, deployments });
    }
    if devices.is_empty() {
        return Err(Error::msg(format!("{MANIFEST} lists no devices")));
    }
    Ok(devices)
}

pub fn load(dir: &Path) -> Result<Vec<Device>> {
    let manifest = dir.join(MANIFEST);
    let bytes = std::fs::read(&manifest).map_err(|e| {
        Error::msg(format!("cannot read {} ({e}); run 'woa-deployer feed update' to download the feed", manifest.display()))
    })?;
    parse_manifest(&String::from_utf8_lossy(&bytes))
}

/// Download the feed and replace the copy in `dir` with it.
///
/// `dir` is only replaced if it is missing, empty, or already holds a feed,
/// so a mistyped folder is never wiped.
pub fn update(net: &mut dyn Net, dir: &Path, reference: &str, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<Vec<Device>> {
    let replaceable = match std::fs::read_dir(dir) {
        Err(_) => !dir.exists(),
        Ok(mut items) => dir.join(MANIFEST).is_file() || items.next().is_none(),
    };
    if !replaceable {
        return Err(Error::msg(format!(
            "{} exists and does not look like a feed (it has no {MANIFEST}); choose another folder",
            dir.display()
        )));
    }
    let parent = dir.parent().ok_or_else(|| Error::msg(format!("{} cannot hold the feed", dir.display())))?;
    std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create {}", parent.display()), e))?;

    let url = format!("https://github.com/{FEED_OWNER}/{FEED_REPOSITORY}/archive/{reference}.zip");
    let archive = parent.join(format!("feed-{}.zip", std::process::id()));
    let staging = parent.join(format!("feed-{}.partial", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let result = net
        .download(&url, &archive, progress)
        .and_then(|()| Archive::open(&archive)?.unpack(&staging, true, &mut |_, _| {}))
        .and_then(|_| load(&staging))
        .and_then(|devices| {
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(|e| Error::io(format!("cannot replace {}", dir.display()), e))?;
            }
            std::fs::rename(&staging, dir).map_err(|e| Error::io(format!("cannot create {}", dir.display()), e))?;
            Ok(devices)
        });
    let _ = std::fs::remove_file(&archive);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::build_zip;
    use crate::functions::context::testing::FakeNet;

    /// Same shape as the published manifest, with made-up content.
    const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<DeployerStore xmlns:exs="https://extendedxmlserializer.github.io/v2" xmlns="clr-namespace:Deployer.Library;assembly=Deployer.Library">
	<Devices exs:type="Device^1">
		<Device>
			<Code>Alpha</Code>
			<FriendlyName>Alpha Phone</FriendlyName>
			<Name>Alpha</Name>
			<Id>1</Id>
			<Deployments exs:type="Deployment^1">
				<Deployment>
					<ScriptPath>Devices\Alpha\Main.txt</ScriptPath>
					<Title>Standard</Title>
					<Description>Deploys to internal memory</Description>
				</Deployment>
			</Deployments>
		</Device>
		<Device>
			<Code>Beta</Code>
			<Name>Beta Board</Name>
			<Deployments exs:type="Deployment^1" />
		</Device>
	</Devices>
</DeployerStore>"#;

    #[test]
    fn the_manifest_lists_devices_and_their_scripts() {
        let devices = parse_manifest(&format!("\u{feff}{MANIFEST_XML}")).unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!((devices[0].code.as_str(), devices[0].name.as_str()), ("Alpha", "Alpha Phone"));
        assert_eq!(
            devices[0].deployments,
            [Deployment {
                title: "Standard".into(),
                description: "Deploys to internal memory".into(),
                script: ["Devices", "Alpha", "Main.txt"].iter().collect(),
            }]
        );
        assert_eq!((devices[1].name.as_str(), devices[1].deployments.len()), ("Beta Board", 0));
        assert!(parse_manifest("<DeployerStore/>").is_err());
        assert!(parse_manifest("not xml").is_err());
    }

    fn feed_net(log: &crate::functions::context::testing::Log) -> FakeNet {
        let zip = build_zip(
            &[
                ("Deployment-Feed-master/", b""),
                ("Deployment-Feed-master/Deployments.xml", MANIFEST_XML.as_bytes()),
                ("Deployment-Feed-master/Devices/Alpha/Main.txt", b"Main { }"),
            ],
            true,
        );
        FakeNet { log: log.clone(), pages: vec![("https://github.com/WOA-Project/Deployment-Feed/archive/master.zip", zip)] }
    }

    #[test]
    fn updating_replaces_a_feed_but_never_another_folder() {
        let root = std::env::temp_dir().join(format!("woa-deployer-feed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let log = Default::default();
        let mut net = feed_net(&log);

        let feed = root.join("Feed");
        assert_eq!(update(&mut net, &feed, "master", &mut |_, _| {}).unwrap().len(), 2);
        assert!(feed.join("Devices/Alpha/Main.txt").is_file());
        std::fs::write(feed.join("stale.txt"), "old").unwrap();
        update(&mut net, &feed, "master", &mut |_, _| {}).unwrap();
        assert!(!feed.join("stale.txt").exists(), "an update replaces the previous copy");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "no temporary files are left behind");

        let documents = root.join("Documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("thesis.docx"), "precious").unwrap();
        let err = update(&mut net, &documents, "master", &mut |_, _| {}).unwrap_err().to_string();
        assert!(err.contains("does not look like a feed"), "{err}");
        assert!(documents.join("thesis.docx").is_file());

        assert!(update(&mut net, &root.join("Other"), "no-such-branch", &mut |_, _| {}).is_err());
        assert!(!root.join("Other").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
