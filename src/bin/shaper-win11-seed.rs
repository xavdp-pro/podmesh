use podmesh::kvm::{
    build_fat12_oemdrv_image, build_iso9660_oemdrv_image, render_windows_seed_payloads,
    sanitize_windows_computer_name, WindowsSeedMode, WindowsUnattendOptions,
};
use serde_json::json;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process;

fn usage_and_exit(code: i32) -> ! {
    eprintln!(
        "Usage: shaper-win11-seed --mode <golden_bake|clone|install> --out <autounattend.img> [options]\n\
         Options:\n\
           --xml-out <Autounattend.xml>   Optional audit path for generated XML\n\
           --name <COMPUTER_NAME>         NetBIOS hostname (<=15 chars, sanitized)\n\
           --user <ADMIN_USER>            Local administrator username (default: shaper)\n\
           --password <ADMIN_PASSWORD>    Local administrator password (required for clone/install)\n\
           --locale <BCP47>               Windows locale (default: fr-FR)\n\
           --timezone <WIN_TZ>            Windows TimeZone (default: Romance Standard Time for fr*)\n\
           --index <WIM_INDEX>            install.wim image index (default: 1)\n\
           --ip <CIDR>                    Static IPv4/CIDR (omit for DHCP)\n\
           --gw <IP>                      Default gateway IPv4\n\
           --dns <IP>                     DNS server IPv4\n\
           --key <PRODUCT_KEY>            Optional KMS/MAK/Retail product key for prod\n\
           --no-auto-sysprep              Stay in Audit Mode after golden_bake instead of resealing\n\
           --cmd <POWERSHELL_LINE>        Repeatable PowerShell command executed at first boot / bake\n\
           --script <PATH_TO_PS1>         Repeatable UTF-8 PowerShell script embedded into first boot / bake"
    );
    process::exit(code);
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let mut mode_raw: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut xml_out: Option<PathBuf> = None;
    let mut computer_name = String::from("SHAPER-WIN11");
    let mut admin_user = String::from("shaper");
    let mut admin_password = String::new();
    let mut locale = String::from("fr-FR");
    let mut time_zone: Option<String> = None;
    let mut image_index: u32 = 1;
    let mut ip_cidr: Option<String> = None;
    let mut gateway_ip: Option<String> = None;
    let mut dns_ip: Option<String> = None;
    let mut product_key: Option<String> = None;
    let mut auto_sysprep = true;
    let mut custom_commands: Vec<String> = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => usage_and_exit(0),
            "--mode" => mode_raw = Some(args.next().ok_or("--mode requires a value")?),
            "--out" => out_path = Some(PathBuf::from(args.next().ok_or("--out requires a path")?)),
            "--xml-out" => {
                xml_out = Some(PathBuf::from(
                    args.next().ok_or("--xml-out requires a path")?,
                ))
            }
            "--name" => computer_name = args.next().ok_or("--name requires a value")?,
            "--user" => admin_user = args.next().ok_or("--user requires a value")?,
            "--password" => admin_password = args.next().ok_or("--password requires a value")?,
            "--locale" => locale = args.next().ok_or("--locale requires a value")?,
            "--timezone" => time_zone = Some(args.next().ok_or("--timezone requires a value")?),
            "--index" => {
                image_index = args
                    .next()
                    .ok_or("--index requires an integer")?
                    .parse::<u32>()?
                    .max(1)
            }
            "--ip" => ip_cidr = Some(args.next().ok_or("--ip requires CIDR")?),
            "--gw" => gateway_ip = Some(args.next().ok_or("--gw requires IP")?),
            "--dns" => dns_ip = Some(args.next().ok_or("--dns requires IP")?),
            "--key" => product_key = Some(args.next().ok_or("--key requires product key")?),
            "--no-auto-sysprep" => auto_sysprep = false,
            "--cmd" => custom_commands.push(args.next().ok_or("--cmd requires a string")?),
            "--script" => {
                let p = args.next().ok_or("--script requires a file path")?;
                let content = fs::read_to_string(&p)?;
                custom_commands.push(content);
            }
            other => return Err(format!("unknown argument '{other}'").into()),
        }
    }

    let mode = WindowsSeedMode::parse(mode_raw.as_deref())?;
    let out = out_path.ok_or("--out <autounattend.img> is required")?;
    if mode != WindowsSeedMode::GoldenBake && admin_password.is_empty() {
        return Err("--password is required for 'clone' and 'install' modes".into());
    }

    let safe_cname = sanitize_windows_computer_name(&computer_name, &admin_user);
    let opts = WindowsUnattendOptions {
        mode,
        computer_name: safe_cname.clone(),
        admin_user: admin_user.clone(),
        admin_password,
        ip_cidr,
        gateway_ip,
        dns_ip,
        locale: locale.clone(),
        time_zone,
        image_index,
        product_key,
        auto_sysprep,
        custom_commands,
    };

    let (xml, ps1) = render_windows_seed_payloads(&opts);
    let is_iso = out
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("iso"))
        .unwrap_or(false);
    let img = if is_iso {
        build_iso9660_oemdrv_image(xml.as_bytes(), Some(ps1.as_bytes()))?
    } else {
        build_fat12_oemdrv_image(xml.as_bytes(), Some(ps1.as_bytes()))?
    };

    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(&out, &img)?;
    fs::set_permissions(&out, fs::Permissions::from_mode(0o600))?;

    if let Some(xp) = &xml_out {
        if let Some(parent) = xp.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(xp, xml.as_bytes())?;
        fs::set_permissions(xp, fs::Permissions::from_mode(0o600))?;
    }

    let blake3_hex = blake3::hash(&img).to_hex().to_string();
    println!(
        "{}",
        json!({
            "ok": true,
            "mode": mode.as_str(),
            "computer_name": safe_cname,
            "admin_user": admin_user,
            "locale": locale,
            "out": out.to_string_lossy(),
            "image_bytes": img.len(),
            "xml_bytes": xml.len(),
            "blake3": blake3_hex,
        })
    );
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("shaper-win11-seed error: {e}");
        process::exit(1);
    }
}
