use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use rpm::{BuildConfig, CompressionType, Dependency, FileOptions, PackageBuilder};

struct Args {
    name: String,
    version: String,
    release: String,
    license: String,
    arch: String,
    summary: String,
    description: String,
    bin_path: PathBuf,
    desktop_path: PathBuf,
    icon_path: Option<PathBuf>,
    output_path: PathBuf,
    auto_req: bool,
}

fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> Result<Args, String> {
    let mut name = None;
    let mut version = None;
    let mut release = Some("1".to_string());
    let mut license = Some("MIT".to_string());
    let mut arch = None;
    let mut summary = None;
    let mut description = None;
    let mut bin_path = None;
    let mut desktop_path = None;
    let mut icon_path = None;
    let mut output_path = None;
    let mut auto_req = false;

    let mut it = iter.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--name" => name = Some(it.next().ok_or("missing value for --name")?),
            "--version" => version = Some(it.next().ok_or("missing value for --version")?),
            "--release" => release = Some(it.next().ok_or("missing value for --release")?),
            "--license" => license = Some(it.next().ok_or("missing value for --license")?),
            "--arch" => arch = Some(it.next().ok_or("missing value for --arch")?),
            "--summary" => summary = Some(it.next().ok_or("missing value for --summary")?),
            "--description" => {
                description = Some(it.next().ok_or("missing value for --description")?)
            }
            "--bin" => bin_path = Some(PathBuf::from(it.next().ok_or("missing value for --bin")?)),
            "--desktop" => {
                desktop_path = Some(PathBuf::from(
                    it.next().ok_or("missing value for --desktop")?,
                ))
            }
            "--icon" => {
                icon_path = Some(PathBuf::from(
                    it.next().ok_or("missing value for --icon")?,
                ))
            }
            "--output" => {
                output_path = Some(PathBuf::from(
                    it.next().ok_or("missing value for --output")?,
                ))
            }
            "--auto-req" => auto_req = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let summary = summary.ok_or("missing required --summary")?;
    let description = description.unwrap_or_else(|| summary.clone());

    Ok(Args {
        name: name.ok_or("missing required --name")?,
        version: version.ok_or("missing required --version")?,
        release: release.unwrap(),
        license: license.unwrap(),
        arch: arch.ok_or("missing required --arch")?,
        summary,
        description,
        bin_path: bin_path.ok_or("missing required --bin")?,
        desktop_path: desktop_path.ok_or("missing required --desktop")?,
        icon_path,
        output_path: output_path.ok_or("missing required --output")?,
        auto_req,
    })
}

fn is_64bit_arch(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64" | "ppc64le" | "s390x" | "riscv64")
}

fn detect_elf_requires(bin_path: &Path, arch: &str) -> Vec<String> {
    let Ok(output) = Command::new("readelf").arg("-d").arg(bin_path).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let suffix = if is_64bit_arch(arch) {
        "()(64bit)"
    } else {
        ""
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut deps = Vec::new();
    for line in stdout.lines() {
        if !line.contains("(NEEDED)") {
            continue;
        }
        if let (Some(start), Some(end)) = (line.find('['), line.rfind(']'))
            && start + 1 < end
        {
            let soname = line[start + 1..end].trim();
            if !soname.is_empty() && !soname.starts_with("linux-vdso") {
                let dep = format!("{soname}{suffix}");
                if !deps.contains(&dep) {
                    deps.push(dep);
                }
            }
        }
    }
    deps
}

fn build_rpm(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let rpm_version = args.version.replace('-', "~");
    let config = BuildConfig::default().compression(CompressionType::Gzip);

    let bin_dest = format!("/usr/bin/{}", args.name);
    let desktop_dest = "/usr/share/applications/ai-usage-monitor.desktop";

    let mut builder = PackageBuilder::new(
        &args.name,
        &rpm_version,
        &args.license,
        &args.arch,
        &args.summary,
    );
    builder
        .using_config(config)
        .release(&args.release)
        .description(&args.description)
        .with_file(
            &args.bin_path,
            FileOptions::new(&bin_dest)
                .permissions(0o755)
                .user("root")
                .group("root"),
        )?
        .with_file(
            &args.desktop_path,
            FileOptions::new(desktop_dest)
                .permissions(0o644)
                .user("root")
                .group("root"),
        )?;

    if let Some(icon_path) = &args.icon_path {
        let icon_dest = format!("/usr/share/icons/hicolor/scalable/apps/{}.svg", args.name);
        builder.with_file(
            icon_path,
            FileOptions::new(&icon_dest)
                .permissions(0o644)
                .user("root")
                .group("root"),
        )?;
    }

    if args.auto_req {
        for dep in detect_elf_requires(&args.bin_path, &args.arch) {
            builder.requires(Dependency::any(dep));
        }
    }

    let pkg = builder.build()?;

    if let Some(parent) = args.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    pkg.write_file(&args.output_path)?;

    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args(env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("rpm-builder: {e}");
            return ExitCode::from(2);
        }
    };

    if let Err(e) = build_rpm(&args) {
        eprintln!("rpm-builder: failed to build RPM: {e}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_parses_valid_rpm_package() {
        let tmp = env::temp_dir().join(format!(
            "ai-usage-monitor-rpm-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let bin_file = tmp.join("ai-usage-monitor");
        let desktop_file = tmp.join("ai-usage-monitor.desktop");
        let icon_file = tmp.join("ai-usage-monitor.svg");
        let out_rpm = tmp.join("ai-usage-monitor-0.1.0-1.x86_64.rpm");

        fs::write(&bin_file, b"\x7fELFdummy-binary-payload").unwrap();
        fs::write(
            &desktop_file,
            b"[Desktop Entry]\nType=Application\nName=AI Usage Monitor\n",
        )
        .unwrap();
        fs::write(&icon_file, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();

        let args = Args {
            name: "ai-usage-monitor".into(),
            version: "0.1.0".into(),
            release: "1".into(),
            license: "MIT".into(),
            arch: "x86_64".into(),
            summary: "AI Usage Monitor".into(),
            description: "Cross-platform HUD overlay".into(),
            bin_path: bin_file,
            desktop_path: desktop_file,
            icon_path: Some(icon_file),
            output_path: out_rpm.clone(),
            auto_req: false,
        };

        build_rpm(&args).expect("build_rpm should succeed");

        let parsed = rpm::Package::open(&out_rpm).expect("generated RPM should parse cleanly");
        assert_eq!(parsed.metadata.get_name().unwrap(), "ai-usage-monitor");
        assert_eq!(parsed.metadata.get_version().unwrap(), "0.1.0");
        assert_eq!(parsed.metadata.get_release().unwrap(), "1");
        assert_eq!(parsed.metadata.get_arch().unwrap(), "x86_64");
        assert_eq!(parsed.metadata.get_license().unwrap(), "MIT");

        let entries = parsed.metadata.get_file_entries().unwrap();
        let paths: Vec<_> = entries
            .iter()
            .map(|e| e.path().to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(paths.iter().any(|p| p == "/usr/bin/ai-usage-monitor"));
        assert!(
            paths
                .iter()
                .any(|p| p == "/usr/share/applications/ai-usage-monitor.desktop")
        );
        assert!(
            paths
                .iter()
                .any(|p| p == "/usr/share/icons/hicolor/scalable/apps/ai-usage-monitor.svg")
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
