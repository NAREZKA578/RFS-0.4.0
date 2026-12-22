//! Compiles the WGSL shader sources to SPIR-V ahead of time.
//!
//! The user decided against moving `naga` into the `rhi` crate, so SPIR-V is
//! produced here and committed as a `.spv` file. That keeps the runtime free
//! of a shader compiler while still letting the sources stay readable WGSL.
//!
//! A normal `cargo test` run CHECKS the committed binaries against their
//! sources and never rewrites them. After editing any `.wgsl`, regenerate
//! explicitly:
//!
//! ```text
//! $env:RFS_WRITE_SPIRV=1; cargo test -p client_tests --test compile_shaders
//! $env:RFS_WRITE_DXIL=1;  cargo test -p client_tests --test compile_shaders
//! ```
//!
//! There is no `#[ignore]`d test to forget: the write is a mode of the same
//! check that runs every time.

use std::path::PathBuf;

/// WGSL source -> SPIR-V bytes, the same path the render tests used before the
/// sources were pre-compiled. Kept here so the generator and the check below
/// cannot drift apart.
pub fn wgsl_to_spirv(source: &str) -> Vec<u8> {
    let module = naga::front::wgsl::parse_str(source).expect("WGSL parse");
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    let info = validator.validate(&module).expect("WGSL validation");
    let words =
        naga::back::spv::write_vec(&module, &info, &naga::back::spv::Options::default(), None)
            .expect("SPIR-V emit");

    let mut bytes = Vec::with_capacity(words.len() * 4);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes
}

fn asset_dir() -> PathBuf {
    // Canonical shader location per AGENTS.md: repo-root assets/shaders/.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("shaders")
}

/// Every `.wgsl` next to a committed `.spv`, kept in step with each other.
fn shader_pairs() -> Vec<(PathBuf, PathBuf)> {
    let dir = asset_dir();
    let mut pairs: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "wgsl"))
        .map(|p| {
            let spv = p.with_extension("spv");
            (p, spv)
        })
        .collect();
    pairs.sort();
    assert!(!pairs.is_empty(), "no .wgsl sources in {}", dir.display());
    pairs
}

/// Regenerates the committed SPIR-V when `RFS_WRITE_SPIRV` is set; the check
/// below is what a normal run does.
fn write_spirv_if_asked() {
    if std::env::var_os("RFS_WRITE_SPIRV").is_none() {
        return;
    }
    for (src, spv) in shader_pairs() {
        let source = std::fs::read_to_string(&src).expect("read WGSL");
        let bytes = wgsl_to_spirv(&source);
        std::fs::write(&spv, &bytes).expect("write SPIR-V");
        println!(
            "{} -> {} ({} bytes)",
            src.display(),
            spv.display(),
            bytes.len()
        );
    }
}

/// Runs in a normal `cargo test` pass. Fails if a committed `.spv` is missing,
/// which is the case a fresh checkout or a forgotten regeneration hits.
#[test]
fn committed_spirv_is_present_and_well_formed() {
    for (src, spv) in shader_pairs() {
        let bytes = std::fs::read(&spv).unwrap_or_else(|e| {
            panic!(
                "{} has no compiled .spv ({e}).\nRun with RFS_WRITE_SPIRV=1: \
                 cargo test -p client_tests --test compile_shaders",
                src.display()
            )
        });

        // SPIR-V is five words of header — magic, version, generator, bound,
        // schema — followed by instructions. There is *no* length field: the
        // module simply ends with the file. So the checks that are meaningful
        // are the magic, a known version, and whole-word size.
        assert!(
            bytes.len() % 4 == 0,
            "{}: not word aligned ({} bytes)",
            spv.display(),
            bytes.len()
        );
        assert!(
            bytes.len() >= 20,
            "{}: shorter than the 5-word header ({} bytes)",
            spv.display(),
            bytes.len()
        );

        let word = |i: usize| {
            u32::from_le_bytes([
                bytes[i * 4],
                bytes[i * 4 + 1],
                bytes[i * 4 + 2],
                bytes[i * 4 + 3],
            ])
        };
        assert_eq!(
            word(0),
            0x0723_0203,
            "{}: bad SPIR-V magic {:#x}",
            spv.display(),
            word(0)
        );

        // Major version 1 is the only one that exists; 0.x was the pre-release
        // numbering and is not valid input.
        let version = word(1);
        assert_eq!(
            version >> 16,
            1,
            "{}: unexpected SPIR-V version {:#x}",
            spv.display(),
            version
        );
        assert!(
            version & 0xFFFF <= 0xFF,
            "{}: implausible SPIR-V version {:#x}",
            spv.display(),
            version
        );
    }
}

/// Runs in a normal `cargo test` pass: the committed `.spv` must be **exactly**
/// what its `.wgsl` compiles to.
///
/// This check is the one that was missing, and its absence cost real time.
/// The shader sources are the truth and the `.spv` files are a build product
/// that happens to be committed. A source edited without regenerating it
/// leaves the old binary in place, the render tests keep running against the
/// old shader, and every one of them stays green - while the change under
/// test never reaches the GPU at all.
///
/// That is not hypothetical: an attempt to measure where the forward shader
/// lost its cluster put the debug output after a `return`, which `naga`
/// rejects, so the rebuild failed, the old `.spv` stayed, and the numbers
/// that came back were the *lighting* output of the previous shader. They
/// were read as a cluster index and cost two wrong conclusions.
///
/// The rebuild is deterministic - the same source always compiles to the same
/// bytes - so the comparison is exact, and a mismatch means one thing: the
/// committed file is stale.
#[test]
fn committed_spirv_matches_its_source() {
    write_spirv_if_asked();
    for (src, spv) in shader_pairs() {
        let source = std::fs::read_to_string(&src).expect("read WGSL");
        let built = wgsl_to_spirv(&source);
        let committed = std::fs::read(&spv).unwrap_or_else(|e| {
            panic!(
                "{} has no compiled .spv ({e}).\nRun with RFS_WRITE_SPIRV=1: \
                 cargo test -p client_tests --test compile_shaders",
                src.display()
            )
        });
        assert!(
            built == committed,
            "{} is stale: the committed {} is not what the source compiles to \
             ({} bytes committed, {} bytes compiled).\nEvery render test is \
             running the old shader. Regenerate with:\n  $env:RFS_WRITE_SPIRV=1; \
             cargo test -p client_tests --test compile_shaders",
            src.display(),
            spv.display(),
            committed.len(),
            built.len()
        );
    }
}

// ---------------------------------------------------------------- DXIL (A1)
//
// The Direct3D 12 half of the shader assets: the same SPIR-V goes through
// spirv-cross to HLSL and then dxc to DXIL. The two tools are external (they
// ship with the Vulkan SDK), so a machine without them SKIPS, the same
// contract the GPU tests keep. The output is committed next to the `.spv`,
// `<shader>.<stage>.dxil`, because a runtime that needed a compiler would be
// the thing A1 is supposed to avoid.

/// One shader stage: the SPIR-V entry point, the DXIL profile, and the names
/// the HLSL entry point may carry, in the order dxc should try them.
///
/// `main` comes first. spirv-cross emits a wrapper `main` that calls the real
/// body (`vert_main`, `frag_main`, `comp_main`); those inner names are also
/// valid dxc entry points, and compiling one of them yields a shader that
/// does nothing. Trying them first committed 37 empty DXIL assets and every
/// container-magic check passed. The wrappers stay as a fallback for a source
/// that has no `main`.
struct Stage {
    suffix: &'static str,
    entry: &'static str,
    profile: &'static str,
    hlsl_names: &'static [&'static str],
}

const STAGES: [Stage; 3] = [
    Stage {
        suffix: "vert",
        entry: "vs_main",
        profile: "vs_6_0",
        hlsl_names: &["main", "vert_main"],
    },
    Stage {
        suffix: "frag",
        entry: "fs_main",
        profile: "ps_6_0",
        hlsl_names: &["main", "frag_main"],
    },
    Stage {
        suffix: "comp",
        entry: "cs_main",
        profile: "cs_6_0",
        hlsl_names: &["main", "comp_main"],
    },
];

/// The stages a WGSL source declares, read from the source itself so the
/// presence check needs no compiler.
fn declared_stages(source: &str) -> Vec<&'static Stage> {
    let mut stages = Vec::new();
    if source.contains("@vertex") {
        stages.push(&STAGES[0]);
    }
    if source.contains("@fragment") {
        stages.push(&STAGES[1]);
    }
    if source.contains("@compute") {
        stages.push(&STAGES[2]);
    }
    stages
}

/// The DXIL file one shader's stage is committed as.
fn dxil_path(spv: &std::path::Path, stage: &Stage) -> PathBuf {
    spv.with_file_name(format!(
        "{}.{}.dxil",
        spv.file_stem().unwrap_or_default().to_string_lossy(),
        stage.suffix
    ))
}

/// spirv-cross and dxc, from the environment, from PATH, or from the
/// repository's Vulkan SDK. `None` means this machine cannot build DXIL.
fn shader_tools() -> Option<(PathBuf, PathBuf)> {
    fn find(name: &str, env: &str) -> Option<PathBuf> {
        if let Ok(path) = std::env::var(env) {
            return Some(PathBuf::from(path));
        }
        let exe = format!("{name}.exe");
        if let Ok(path) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path) {
                let candidate = dir.join(&exe);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("UPl")
            .join("installers")
            .join("vul")
            .join("Bin")
            .join(&exe);
        sdk.is_file().then_some(sdk)
    }
    Some((
        find("spirv-cross", "RFS_SPIRV_CROSS")?,
        find("dxc", "RFS_DXC")?,
    ))
}

/// Compiles every shader stage into its committed DXIL when `RFS_WRITE_DXIL`
/// is set; the check below is what a normal run does.
fn write_dxil_if_asked() {
    if std::env::var_os("RFS_WRITE_DXIL").is_none() {
        return;
    }
    use std::process::Command;

    let Some((spirv_cross, dxc)) = shader_tools() else {
        eprintln!("skipped: spirv-cross and dxc are not installed");
        return;
    };
    for (src, spv) in shader_pairs() {
        let source = std::fs::read_to_string(&src).expect("read WGSL");
        for stage in declared_stages(&source) {
            // The HLSL is committed too: D3D11 has no DXIL path, it compiles
            // this source with D3DCompile into SM 5.0 at runtime.
            let hlsl = spv.with_file_name(format!(
                "{}.{}.hlsl",
                spv.file_stem().unwrap_or_default().to_string_lossy(),
                stage.suffix
            ));
            let status = Command::new(&spirv_cross)
                .args([
                    "--hlsl",
                    "--shader-model",
                    "50",
                    "--stage",
                    stage.suffix,
                    "--entry",
                    stage.entry,
                ])
                .arg(&spv)
                .arg("--output")
                .arg(&hlsl)
                .status()
                .expect("run spirv-cross");
            if !status.success() || !hlsl.is_file() {
                eprintln!("{}: no {} stage in the SPIR-V", spv.display(), stage.suffix);
                continue;
            }
            let target = dxil_path(&spv, stage);
            let mut built = false;
            for name in stage.hlsl_names {
                let status = Command::new(&dxc)
                    .args(["-T", stage.profile, "-E", name])
                    .arg(&hlsl)
                    .arg("-Fo")
                    .arg(&target)
                    .status()
                    .expect("run dxc");
                if status.success() && target.is_file() {
                    println!("{} -> {} ({name})", src.display(), target.display());
                    built = true;
                    break;
                }
            }
            assert!(
                built,
                "{}: dxc refused the {} stage",
                spv.display(),
                stage.suffix
            );
        }
    }
}

/// Runs in a normal pass: every declared stage has its committed DXIL (a
/// DXBC container) and its committed HLSL source (what D3D11 compiles).
#[test]
fn committed_dxil_is_present_and_well_formed() {
    write_dxil_if_asked();
    for (src, spv) in shader_pairs() {
        let source = std::fs::read_to_string(&src).expect("read WGSL");
        for stage in declared_stages(&source) {
            let path = dxil_path(&spv, stage);
            let bytes = std::fs::read(&path).unwrap_or_else(|e| {
                panic!(
                    "{} has no committed DXIL ({e}).\nRun with RFS_WRITE_DXIL=1: \
                     cargo test -p client_tests --test compile_shaders",
                    path.display()
                )
            });
            assert!(bytes.len() > 4, "{} is empty", path.display());
            assert_eq!(
                &bytes[..4],
                b"DXBC",
                "{} is not a DXBC/DXIL container",
                path.display()
            );
            // The container magic proves nothing about what is inside: 37
            // committed DXIL assets were valid containers holding `ret void`,
            // because dxc was pointed at spirv-cross's helper entry. With dxc
            // available, disassemble and require the real entry point.
            if let Some((_, dxc)) = shader_tools() {
                let dump = std::process::Command::new(&dxc)
                    .arg("-dumpbin")
                    .arg(&path)
                    .output()
                    .unwrap_or_else(|e| panic!("cannot run {}: {e}", dxc.display()));
                let text = String::from_utf8_lossy(&dump.stdout);
                assert!(
                    dump.status.success(),
                    "{}: dxc -dumpbin failed:\n{text}",
                    path.display()
                );
                assert!(
                    text.contains("@main("),
                    "{}: the DXIL entry point is not `main`; an empty helper was \
                     compiled.\nRun with RFS_WRITE_DXIL=1: \
                     cargo test -p client_tests --test compile_shaders",
                    path.display()
                );
                if stage.suffix == "vert" {
                    assert!(
                        text.contains("OutputPositionPresent=1"),
                        "{}: a vertex shader with no output position writes nothing",
                        path.display()
                    );
                }
            }
            let hlsl = path.with_extension("hlsl");
            let text = std::fs::read_to_string(&hlsl).unwrap_or_else(|e| {
                panic!("{} has no committed HLSL source ({e})", hlsl.display())
            });
            assert!(!text.trim().is_empty(), "{} is empty", hlsl.display());
        }
    }
}
