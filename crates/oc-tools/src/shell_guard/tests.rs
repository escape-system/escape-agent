use super::*;

#[test]
fn allows_safe_commands() {
    assert!(check_shell_command("cargo test --workspace").is_ok());
    assert!(check_shell_command("cargo check").is_ok());
    assert!(check_shell_command("git status").is_ok());
    assert!(check_shell_command("ls -la src/").is_ok());
    assert!(check_shell_command("npm test").is_ok());
    assert!(check_shell_command("pytest tests/").is_ok());
}

#[test]
fn exempts_help_and_version_flags() {
    assert!(check_shell_command("vite --version").is_ok());
    assert!(check_shell_command("npm run dev --help").is_ok());
    assert!(check_shell_command("python3 -m http.server -h").is_ok());
}

#[test]
fn blocks_hardline_catastrophic_commands() {
    assert!(check_shell_command("rm -rf /").is_err());
    assert!(check_shell_command("rm -rf /*").is_err());
    assert!(check_shell_command("rm -rf ~").is_err());
    assert!(check_shell_command("rm -rf $HOME").is_err());
    assert!(check_shell_command(":(){ :|:& };:").is_err());
    assert!(check_shell_command("echo bad > /dev/sda").is_err());
    assert!(check_shell_command("reboot").is_err());
    assert!(check_shell_command("shutdown -h now").is_err());
    // Regression for ses_e3922412df48OEb4ewmuhNpQRy: `rm -f out/...` followed
    // by a README heredoc containing `| URL_PATH | / |` and `--enable-unsafe-swiftshader`
    // must not be mistaken for `rm -rf /`.
    assert!(
        check_shell_command(
            "cd /root/workspace/.verify && rm -f out/cube2.canvas.png out/cube3.canvas.png && cat > README.md <<'EOF'\n\
             | URL_PATH | / | path to open |\n\
             --no-sandbox --enable-unsafe-swiftshader\n\
             python3 -m http.server\n\
             EOF\n\
             ls -l /root/workspace/.verify"
        )
        .is_ok()
    );
    // Piped commands containing `/` in downstream filter clauses must not be
    // mistaken for `rm -rf /`.
    assert!(
        check_shell_command("rm -rf /tmp/web-dist-bak-123 2>&1 | awk -F / '{print $NF}'").is_ok()
    );
    // Bypass regressions: `--help`, path-qualified `/bin/rm`, `\rm`, and tab separators.
    assert!(check_shell_command("rm -rf / # --help").is_err());
    assert!(check_shell_command("/bin/rm -rf /").is_err());
    assert!(check_shell_command("/usr/bin/rm -rf /*").is_err());
    assert!(check_shell_command("\\rm -rf ~").is_err());
    assert!(check_shell_command("rm\t-rf /").is_err());
}

#[test]
fn blocks_foreground_dev_servers_and_backgrounding() {
    assert!(check_shell_command("npm run dev").is_err());
    assert!(check_shell_command("pnpm dev").is_err());
    assert!(check_shell_command("vite").is_err());
    assert!(check_shell_command("next dev").is_err());
    assert!(check_shell_command("python3 -m http.server 8080").is_err());
    assert!(check_shell_command("cargo watch -x check").is_err());
    assert!(check_shell_command("docker compose up").is_err());
    // Trailing ampersand
    assert!(check_shell_command("sleep 100 &").is_err());
    assert!(check_shell_command("nohup sleep 100").is_err());
    assert!(
        check_shell_command(
            "cd /root/horse && setsid nohup python3 -m http.server 8123 >/dev/null 2>&1 & sleep 1"
        )
        .is_err()
    );
    assert!(check_shell_command("cd /root/horse && python3 -m http.server 8123").is_err());

    // Bounded verification command with inline ephemeral server is allowed
    assert!(
        check_shell_command(
            "cd /root/horse && python3 -m http.server 8123 > /dev/null 2>&1 & SRV=$!; sleep 1; node verify_test.js; kill $SRV 2>/dev/null || true"
        )
        .is_ok()
    );
    assert!(
        check_shell_command(
            "python3 -m http.server 8123 --directory /root/horse >/dev/null 2>&1 & PID=$!; sleep 1; node /tmp/test_horse.js; kill $PID"
        )
        .is_ok()
    );

    // But docker compose up -d is allowed
    assert!(check_shell_command("docker compose up -d").is_ok());
}

#[test]
fn blocks_shell_guard_bypass_regressions() {
    for blocked in [
        "/bin/bash <<'EOF'\nrm -rf /\nEOF",
        "python3 <<'EOF'\nimport shutil; shutil.rmtree('/')\nEOF",
        "npm run dev -- --help",
        "vite # --help",
        "rm -rf \"/\"",
        "rm -rf //",
        "sh -c \"rm -rf /\"",
        "echo bad >/dev/sda",
        "dd if=/dev/zero of=/dev/nvme0n1",
        "sudo reboot",
        "Remove-Item C:\\ -Recurse -Force",
    ] {
        assert!(
            check_shell_command(blocked).is_err(),
            "must block bypass: {blocked}"
        );
    }
    assert!(check_shell_command("echo \"a; nohup b\"").is_ok());
}
