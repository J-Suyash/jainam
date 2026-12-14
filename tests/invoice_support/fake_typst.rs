// Standalone synthetic native test compiler. MODE and TRACE are prepended by
// tests/invoice_renderer.rs before invoking the installed Rust test toolchain.
// Never used as a production fallback or claimed as actual Typst output.
use std::{env, fs, io::Write, path::Path, thread, time::Duration};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "--descendant") {
        loop {
            fs::write(
                format!("{TRACE}.heartbeat"),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
                    .to_string(),
            )
            .unwrap();
            thread::sleep(Duration::from_millis(10));
        }
    }
    let phase = if args == ["--version"] {
        "version"
    } else if args.iter().any(|s| s == "png") {
        "png"
    } else {
        "pdf"
    };
    let root = env::current_dir().unwrap();
    let mut bytes = Vec::new();
    for name in [
        "source.json",
        "invoice.json",
        "business.json",
        "common.typ",
        "invoice-a4.typ",
        "receipt-thermal.typ",
        "fonts/FiraSans-Regular.ttf",
        "fonts/FiraSans-Bold.ttf",
        "fonts/FiraSans-Italic.ttf",
    ] {
        if let Ok(data) = fs::read(root.join(name)) {
            bytes.extend(data);
        }
    }
    let hash = bytes.iter().fold(14695981039346656037_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(1099511628211)
    });
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(TRACE)
            .unwrap(),
        "{phase} {hash} {}",
        std::process::id()
    )
    .unwrap();
    if phase == "version" {
        if MODE == "version-hang" {
            loop {
                thread::sleep(Duration::from_secs(1));
            }
        }
        println!(
            "{}",
            if MODE == "version-bad" {
                "typst 0.15.1 (wrong)"
            } else {
                "typst 0.15.1 (synthetic)"
            }
        );
        return;
    }
    assert!(args.windows(2).any(|a| a == ["--jobs", "1"]));
    assert!(args.iter().any(|a| a == "--ignore-system-fonts"));
    assert!(args.iter().any(|a| a == "--package-path"));
    assert_eq!(env::var("SOURCE_DATE_EPOCH").unwrap(), "0");
    if MODE == "nonzero" {
        std::process::exit(23);
    }
    if MODE == "stderr" {
        eprintln!("synthetic warning requiring review");
        return;
    }
    if MODE == "diagnostics" {
        eprintln!("{}", "x".repeat(70 * 1024));
        return;
    }
    if MODE == "compile-hang" || MODE == "child-hang" {
        if MODE == "child-hang" {
            let child = std::process::Command::new(env::current_exe().unwrap())
                .arg("--descendant")
                .spawn()
                .unwrap();
            fs::write(format!("{TRACE}.pid"), child.id().to_string()).unwrap();
        }
        loop {
            thread::sleep(Duration::from_secs(1));
        }
    }
    let output = Path::new(args.last().unwrap());
    let thermal58 = args.iter().any(|a| a == "thermal-width=58");
    let thermal80 = args.iter().any(|a| a == "thermal-width=80");
    let (w, h) = if thermal58 {
        (58.0 * 72.0 / 25.4, 500.0)
    } else if thermal80 {
        (80.0 * 72.0 / 25.4, 400.0)
    } else {
        (595.2756, 841.8898)
    };
    let pages = if MODE == "multipage" {
        2
    } else if MODE == "too-many-pdf" {
        17
    } else {
        1
    };
    if phase == "pdf" {
        if MODE == "no-pdf" {
            return;
        }
        if MODE == "bad-pdf" {
            fs::write(output, b"%PDF-1.7\nnot a valid PDF").unwrap();
            return;
        }
        if MODE == "pdf-symlink" {
            std::os::unix::fs::symlink(root.join("invoice.json"), output).unwrap();
            return;
        }
        let mut bytes = pdf(w, if MODE == "huge-pdf" { 100000.0 } else { h }, pages);
        if MODE == "bad-xref" {
            let i = bytes.windows(9).position(|w| w == b"startxref").unwrap();
            bytes[i + 10] = b'9';
        }
        if MODE == "excess-output" {
            bytes.resize(9 * 1024 * 1024, b'x');
        }
        fs::write(output, bytes).unwrap();
        if MODE == "input-write" {
            fs::set_permissions(root.join("invoice.json"), {
                use std::os::unix::fs::PermissionsExt;
                fs::Permissions::from_mode(0o600)
            })
            .unwrap();
            fs::write(root.join("invoice.json"), b"changed").unwrap();
        }
        if MODE == "input-add" {
            fs::set_permissions(&root, {
                use std::os::unix::fs::PermissionsExt;
                fs::Permissions::from_mode(0o700)
            })
            .unwrap();
            fs::write(root.join("extra-input.json"), b"unreviewed").unwrap();
        }
        if MODE == "compiler-write" {
            use std::os::unix::fs::PermissionsExt;
            let compiler = root.join("../tool/typst");
            fs::set_permissions(&compiler, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(compiler, b"replaced compiler").unwrap();
        }
        return;
    }
    if MODE == "no-png" {
        return;
    }
    let ppi: f64 = args[args.iter().position(|s| s == "--ppi").unwrap() + 1]
        .parse()
        .unwrap();
    for page in 1..=if MODE == "extra-page" {
        pages + 1
    } else {
        pages
    } {
        let path = args.last().unwrap().replace("{p}", &page.to_string());
        if MODE == "bad-png" {
            fs::write(path, b"not a png").unwrap();
            continue;
        }
        if MODE == "png-symlink" {
            std::os::unix::fs::symlink(root.join("invoice.json"), path).unwrap();
            continue;
        }
        let (mut width, height) = (
            (w * ppi / 72.0).ceil() as u32,
            (h * ppi / 72.0).ceil() as u32,
        );
        if MODE == "png-size" {
            width += 100;
        }
        let mut bytes = png(width, height, MODE);
        if MODE == "png-crc" {
            bytes[29] ^= 1;
        }
        fs::write(path, bytes).unwrap();
    }
}

fn pdf(w: f64, h: f64, pages: usize) -> Vec<u8> {
    let contents = pages + 3;
    let mut objects = vec![
        format!(
            "<</Type/Pages/Count {pages}/Kids[{}]>>",
            (3..3 + pages)
                .map(|i| format!("{i} 0 R "))
                .collect::<String>()
        ),
        "<</Type/Catalog/Pages 1 0 R>>".into(),
    ];
    for _ in 0..pages {
        objects.push(format!("<</Type/Page/Parent 1 0 R/Resources<<>>/MediaBox[0 0 {w} {h}]/Contents {contents} 0 R>>"));
    }
    objects.push("<</Length 0>>\nstream\n\nendstream".into());
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = vec![0];
    for (i, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\n", offsets.len()).as_bytes());
    for offset in offsets.iter().skip(1) {
        bytes.extend_from_slice(format!("{offset:010} 00000 n\n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<</Size {}/Root 2 0 R>>\nstartxref\n{xref}\n%%EOF",
            offsets.len()
        )
        .as_bytes(),
    );
    bytes
}
fn crc(bytes: &[u8]) -> u32 {
    let mut value = !0_u32;
    for b in bytes {
        value ^= u32::from(*b);
        for _ in 0..8 {
            value = if value & 1 == 1 {
                0xedb88320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
    }
    !value
}
fn chunk(bytes: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(data);
    let crc = crc(&bytes[bytes.len() - data.len() - 4..]);
    bytes.extend_from_slice(&crc.to_be_bytes());
}
fn png(width: u32, height: u32, mode: &str) -> Vec<u8> {
    let mut raw = vec![255; ((width * 4 + 1) * height) as usize];
    for row in raw.chunks_mut(width as usize * 4 + 1) {
        row[0] = 0;
    }
    if mode == "png-expansion" {
        raw.push(0);
    }
    if mode == "png-filter" {
        raw[0] = 5;
    }
    let mut z = vec![0x78, 0x01];
    for (i, part) in raw.chunks(65535).enumerate() {
        z.push(u8::from((i + 1) * 65535 >= raw.len()));
        let length = part.len() as u16;
        z.extend_from_slice(&length.to_le_bytes());
        z.extend_from_slice(&(!length).to_le_bytes());
        z.extend_from_slice(part);
    }
    let (mut a, mut b) = (1_u32, 0_u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    if mode == "png-adler" {
        let last = z.len() - 1;
        z[last] ^= 1;
    }
    if mode == "png-deflate" {
        z[2] = 7;
    }
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = width.to_be_bytes().to_vec();
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut bytes, b"IHDR", &header);
    chunk(&mut bytes, b"IDAT", &z);
    chunk(&mut bytes, b"IEND", &[]);
    bytes
}
