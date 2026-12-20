//! Iniciar GPU con Windows mediante el Programador de tareas.
//!
//! Se usa una tarea al iniciar sesión con "máximos privilegios" para que Windows NO pida permiso de
//! administrador cada vez (hace falta para aplicar overclock y LED). La tarea se define por XML porque
//! las tareas creadas con parámetros de schtasks se detienen solas a las 72 h y no arrancan con batería.
//!
//! El usuario se identifica por su SID (inequívoco con cuentas Microsoft, Azure AD o dominios locales);
//! si no se puede obtener, se usa `DOMINIO\Usuario`. Además se activa el reinicio automático si el
//! proceso falla al arrancar, y se migra la tarea antigua «GPU PY» a la nueva «GPU».

use crate::core::APP_NAME;
use crate::error::{HwError, HwResult};
use std::path::{Path, PathBuf};

pub const TASK_NAME: &str = APP_NAME;
/// Nombres de tarea usados por versiones anteriores (se migran y borran solos).
pub const LEGACY_TASK_NAMES: [&str; 2] = ["GPU PY", "GPU-PY"];

/// Resultado de ejecutar un comando externo.
#[derive(Debug, Clone, Default)]
pub struct CmdResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub type Runner<'a> = &'a dyn Fn(&[String]) -> std::io::Result<CmdResult>;

pub fn is_supported() -> bool {
    cfg!(windows)
}

/// (ejecutable, argumentos, carpeta de trabajo) con los que arranca la tarea.
pub fn launch_command(exe_override: Option<&Path>) -> (String, String, String) {
    let exe: PathBuf = exe_override
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::install::autostart_exe);
    let dir = exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    (exe.display().to_string(), "--startup".to_string(), dir)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn build_task_xml(exe: &str, args: &str, workdir: &str, user: &str, delay_s: u32) -> String {
    let (e, name) = (escape, escape(APP_NAME));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Inicia {name} al iniciar sesión (overclock, LED y ventiladores).</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
      <Delay>PT{delay_s}S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user = e(user),
        exe = e(exe),
        args = e(args),
        workdir = e(workdir),
    )
}

/// SID del usuario actual (Windows), p. ej. `S-1-5-21-...`.
#[cfg(windows)]
fn current_user_sid() -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // SAFETY: se consultan APIs de Windows con búferes del tamaño devuelto por el sistema; todos los
    // manejadores y cadenas reservadas se liberan antes de salir.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return None;
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf: Vec<usize> = if len == 0 {
            Vec::new()
        } else {
            vec![0; (len as usize).div_ceil(std::mem::size_of::<usize>())]
        };
        let ok = !buf.is_empty()
            && GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) != 0;
        CloseHandle(token);
        if !ok {
            return None;
        }
        // `buf` está alineado a `usize`, suficiente para TOKEN_USER.
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut raw: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut raw) == 0 || raw.is_null() {
            return None;
        }
        let mut n = 0usize;
        while *raw.add(n) != 0 {
            n += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(raw, n));
        LocalFree(raw.cast());
        Some(sid)
    }
}

/// Usuario para la tarea: SID si está disponible; si no, `DOMINIO\Usuario`.
pub fn current_user() -> String {
    #[cfg(windows)]
    if let Some(sid) = current_user_sid() {
        return sid;
    }
    let dom = std::env::var("USERDOMAIN").unwrap_or_default();
    let usr = std::env::var("USERNAME").unwrap_or_default();
    if dom.is_empty() {
        usr
    } else {
        format!("{dom}\\{usr}")
    }
}

#[cfg(windows)]
fn decode_console(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
    if bytes.is_empty() {
        return String::new();
    }
    // SAFETY: se pasa la longitud real del búfer y se reserva la salida indicada por la API.
    unsafe {
        let n = MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; n as usize];
        let m = MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            n,
        );
        if m <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        buf.truncate(m as usize);
        String::from_utf16_lossy(&buf)
    }
}

/// Ejecuta un comando sin abrir ventana de consola (Windows).
pub fn system_runner(cmd: &[String]) -> std::io::Result<CmdResult> {
    let mut c = std::process::Command::new(&cmd[0]);
    c.args(&cmd[1..]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let o = c.output()?;
    #[cfg(windows)]
    let (stdout, stderr) = (decode_console(&o.stdout), decode_console(&o.stderr));
    #[cfg(not(windows))]
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    );
    Ok(CmdResult {
        code: o.status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

fn cmd(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn denied(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("denied") || m.contains("denegado")
}

/// Ejecutable que lanza la tarea (campo `<Command>` del XML de la tarea).
pub fn parse_task_command(xml: &str) -> Option<String> {
    let start = xml.find("<Command>")? + "<Command>".len();
    let end = xml[start..].find("</Command>")? + start;
    let raw = xml[start..end].trim();
    let decoded = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    Some(decoded.trim().trim_matches('"').to_string())
}

pub fn task_command() -> Option<String> {
    task_command_with(&system_runner)
}

pub fn task_command_with(run: Runner) -> Option<String> {
    let r = run(&cmd(&["schtasks", "/Query", "/TN", TASK_NAME, "/XML"])).ok()?;
    (r.code == 0)
        .then(|| parse_task_command(&r.stdout))
        .flatten()
}

/// ¿La tarea apunta a un archivo que ya no existe? (causa típica de «no abre con Windows»: se movió, se
/// borró la descarga o se recompiló en otra carpeta).
pub fn task_is_broken(command: &str) -> bool {
    !Path::new(command).exists()
}

/// ¿La ruta de la tarea es el mismo archivo que `exe`? (comparación canónica; sin distinguir mayúsculas
/// en Windows).
pub fn same_exe(command: &str, exe: &Path) -> bool {
    let Ok(a) = Path::new(command).canonicalize() else {
        return false;
    };
    let Ok(b) = exe.canonicalize() else {
        return false;
    };
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn task_exists_with(run: Runner, name: &str) -> bool {
    run(&cmd(&["schtasks", "/Query", "/TN", name])).is_ok_and(|r| r.code == 0)
}

/// Nombres de tareas antiguas que todavía existen.
pub fn legacy_tasks_with(run: Runner) -> Vec<&'static str> {
    LEGACY_TASK_NAMES
        .iter()
        .copied()
        .filter(|n| task_exists_with(run, n))
        .collect()
}

/// Informe para `gpu --autostart status`.
pub fn status_report(run: Runner, supported: bool) -> String {
    if !supported {
        return "Inicio con Windows: no disponible en este sistema.".into();
    }
    let enabled = is_enabled_with(run);
    let mut out = vec![format!(
        "Inicio con Windows: {}",
        if enabled { "ACTIVADO" } else { "desactivado" }
    )];
    out.push(format!("Tarea programada: «{TASK_NAME}»"));
    if enabled {
        match task_command_with(run) {
            Some(c) => {
                let state = if task_is_broken(&c) {
                    "NO EXISTE ← la tarea apunta a un archivo que ya no está"
                } else {
                    "existe"
                };
                out.push(format!("La tarea ejecuta: {c} ({state})"));
            }
            None => out.push("No se pudo leer el ejecutable de la tarea.".into()),
        }
        if let Ok(r) = run(&cmd(&[
            "schtasks", "/Query", "/TN", TASK_NAME, "/V", "/FO", "LIST",
        ])) {
            out.push(format!("\nDetalle de Windows:\n{}", r.stdout.trim()));
        }
    }
    let legacy = legacy_tasks_with(run);
    if !legacy.is_empty() {
        out.push(format!(
            "Tareas antiguas detectadas: {} (se migran y eliminan al abrir GPU).",
            legacy.join(", ")
        ));
    }
    out.push(format!(
        "Registro de arranque: {}",
        crate::applog::log_path().display()
    ));
    out.join("\n")
}

pub fn is_enabled() -> bool {
    is_supported() && is_enabled_with(&system_runner)
}

pub fn is_enabled_with(run: Runner) -> bool {
    task_exists_with(run, TASK_NAME)
}

pub fn enable(delay_s: u32, exe_override: Option<&Path>) -> HwResult<()> {
    enable_with(&system_runner, delay_s, exe_override, is_supported())
}

pub fn enable_with(
    run: Runner,
    delay_s: u32,
    exe_override: Option<&Path>,
    supported: bool,
) -> HwResult<()> {
    if !supported {
        return Err(HwError::new(
            "El inicio con el sistema solo está disponible en Windows.",
        ));
    }
    let (exe, args, workdir) = launch_command(exe_override);
    let xml = build_task_xml(&exe, &args, &workdir, &current_user(), delay_s);

    // schtasks espera el XML en UTF-16 LE con BOM. Nombre único por llamada: varias instancias o pruebas
    // concurrentes no deben pisarse el archivo temporal.
    static XML_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = XML_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("gpu_task_{}_{seq}.xml", std::process::id()));
    let bytes: Vec<u8> = std::iter::once(0xFEFFu16)
        .chain(xml.encode_utf16())
        .flat_map(|u| u.to_le_bytes())
        .collect();
    std::fs::write(&path, bytes)
        .map_err(|e| HwError::new(format!("No se pudo escribir el XML de la tarea: {e}")))?;
    let result = run(&cmd(&[
        "schtasks",
        "/Create",
        "/TN",
        TASK_NAME,
        "/XML",
        &path.display().to_string(),
        "/F",
    ]));
    let _ = std::fs::remove_file(&path);

    let r = result.map_err(|e| HwError::new(format!("No se pudo ejecutar schtasks: {e}")))?;
    if r.code != 0 {
        let raw = if r.stderr.trim().is_empty() {
            &r.stdout
        } else {
            &r.stderr
        };
        let mut msg = raw.trim().to_string();
        if denied(&msg) {
            msg =
                "Acceso denegado. Abre GPU como Administrador para activar el inicio con Windows."
                    .into();
        }
        return Err(HwError::new(if msg.is_empty() {
            "schtasks devolvió un error.".to_string()
        } else {
            msg
        }));
    }
    // La tarea nueva ya existe: retira las de versiones anteriores para que no arranquen las dos.
    for old in LEGACY_TASK_NAMES {
        let _ = run(&cmd(&["schtasks", "/Delete", "/TN", old, "/F"]));
    }
    Ok(())
}

pub fn disable() -> HwResult<()> {
    disable_with(&system_runner, is_supported())
}

pub fn disable_with(run: Runner, supported: bool) -> HwResult<()> {
    if !supported {
        return Ok(());
    }
    let r = run(&cmd(&["schtasks", "/Delete", "/TN", TASK_NAME, "/F"]))
        .map_err(|e| HwError::new(format!("No se pudo ejecutar schtasks: {e}")))?;
    for old in LEGACY_TASK_NAMES {
        let _ = run(&cmd(&["schtasks", "/Delete", "/TN", old, "/F"]));
    }
    if r.code != 0 && is_enabled_with(run) {
        let raw = if r.stderr.trim().is_empty() {
            &r.stdout
        } else {
            &r.stderr
        };
        let mut msg = raw.trim().to_string();
        if denied(&msg) {
            msg = "Acceso denegado. Abre GPU como Administrador.".into();
        }
        return Err(HwError::new(if msg.is_empty() {
            "No se pudo eliminar la tarea.".to_string()
        } else {
            msg
        }));
    }
    Ok(())
}

/// Migra la tarea de versiones anteriores («GPU PY») a la nueva («GPU»): crea la nueva si no existe y
/// elimina las antiguas. Devuelve un mensaje si hizo algo.
pub fn migrate_legacy_with(
    run: Runner,
    supported: bool,
    exe_override: Option<&Path>,
) -> HwResult<Option<String>> {
    if !supported {
        return Ok(None);
    }
    let legacy = legacy_tasks_with(run);
    if legacy.is_empty() {
        return Ok(None);
    }
    let had_current = task_exists_with(run, TASK_NAME);
    if !had_current {
        enable_with(run, 20, exe_override, true)?;
    }
    for old in &legacy {
        let _ = run(&cmd(&["schtasks", "/Delete", "/TN", old, "/F"]));
    }
    let msg = if had_current {
        format!(
            "tareas de inicio antiguas eliminadas: {}",
            legacy.join(", ")
        )
    } else {
        format!(
            "tarea de inicio antigua ({}) migrada a «{TASK_NAME}»",
            legacy.join(", ")
        )
    };
    Ok(Some(format!("inicio con Windows: {msg}")))
}

/// Si la tarea activa apunta a un ejecutable que ya no existe, o a otra copia distinta de la que
/// debería usar, la vuelve a crear con el ejecutable actual. Devuelve un mensaje si la reparó.
pub fn repair_broken_task_with(
    run: Runner,
    supported: bool,
    exe_override: Option<&Path>,
) -> HwResult<Option<String>> {
    if !supported || !is_enabled_with(run) {
        return Ok(None);
    }
    let Some(command) = task_command_with(run) else {
        return Ok(None);
    };
    let target = exe_override
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::install::autostart_exe);
    let broken = task_is_broken(&command);
    let mismatched = !broken && target.exists() && !same_exe(&command, &target);
    if !broken && !mismatched {
        return Ok(None);
    }
    enable_with(run, 20, Some(&target), true)?;
    let reason = if broken {
        format!("apuntaba a {command}, que no existe")
    } else {
        format!("apuntaba a otra copia ({command})")
    };
    Ok(Some(format!(
        "inicio con Windows: tarea reparada ({reason})"
    )))
}

/// Migración + reparación automática al abrir la aplicación (solo tiene efecto si la tarea existe).
pub fn auto_migrate_or_repair(exe_override: Option<&Path>) -> HwResult<Option<String>> {
    auto_migrate_or_repair_with(&system_runner, is_supported(), exe_override)
}

pub fn auto_migrate_or_repair_with(
    run: Runner,
    supported: bool,
    exe_override: Option<&Path>,
) -> HwResult<Option<String>> {
    let mut msgs = Vec::new();
    if let Some(m) = migrate_legacy_with(run, supported, exe_override)? {
        msgs.push(m);
    }
    if let Some(m) = repair_broken_task_with(run, supported, exe_override)? {
        msgs.push(m);
    }
    Ok((!msgs.is_empty()).then(|| msgs.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// Simula `schtasks` con un mapa de tareas en memoria (el XML se guarda tal como lo lee de `/XML`).
    struct FakeSchtasks {
        tasks: RefCell<BTreeMap<String, String>>,
    }

    impl FakeSchtasks {
        fn new(initial: &[(&str, &str)]) -> Self {
            Self {
                tasks: RefCell::new(
                    initial
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            }
        }
        fn runner(&self) -> impl Fn(&[String]) -> std::io::Result<CmdResult> + '_ {
            move |c: &[String]| {
                let get = |flag: &str| c.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
                let tn = get("/TN");
                let res = match c.get(1).map(String::as_str) {
                    Some("/Create") => {
                        let file = get("/XML").unwrap_or_default();
                        let raw = std::fs::read(&file)?;
                        let units: Vec<u16> = raw
                            .chunks_exact(2)
                            .map(|b| u16::from_le_bytes([b[0], b[1]]))
                            .collect();
                        let xml = String::from_utf16_lossy(units.get(1..).unwrap_or(&[]));
                        self.tasks.borrow_mut().insert(tn.unwrap_or_default(), xml);
                        CmdResult::default()
                    }
                    Some("/Query") => match tn
                        .as_deref()
                        .and_then(|n| self.tasks.borrow().get(n).cloned())
                    {
                        Some(xml) if c.iter().any(|x| x == "/XML") => CmdResult {
                            code: 0,
                            stdout: xml,
                            ..Default::default()
                        },
                        Some(_) => CmdResult {
                            code: 0,
                            stdout: "Listo".into(),
                            ..Default::default()
                        },
                        None => CmdResult {
                            code: 1,
                            stderr: "ERROR: no existe.".into(),
                            ..Default::default()
                        },
                    },
                    Some("/Delete") => {
                        let existed = tn
                            .as_ref()
                            .is_some_and(|n| self.tasks.borrow_mut().remove(n).is_some());
                        CmdResult {
                            code: if existed { 0 } else { 1 },
                            ..Default::default()
                        }
                    }
                    _ => CmdResult::default(),
                };
                Ok(res)
            }
        }
    }

    #[test]
    fn xml_escapes_and_contains_fields() {
        let x = build_task_xml(r"C:\A&B\GPU.exe", "--startup", r"C:\A&B", r"PC\Ana<1>", 20);
        assert!(x.contains(r"<Command>C:\A&amp;B\GPU.exe</Command>"));
        assert!(x.contains("<UserId>PC\\Ana&lt;1&gt;</UserId>"));
        assert!(x.contains("<Delay>PT20S</Delay>"));
        assert!(x.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(
            x.contains("<RestartOnFailure>")
                && x.contains("<Interval>PT1M</Interval>")
                && x.contains("<Count>3</Count>")
        );
        assert!(x.contains("<Enabled>true</Enabled>"));
    }

    #[test]
    fn enable_reports_denied_in_spanish() {
        let run = |_: &[String]| {
            Ok(CmdResult {
                code: 1,
                stderr: "ERROR: Access is denied.".into(),
                ..Default::default()
            })
        };
        let e = enable_with(&run, 20, Some(Path::new("/x/GPU.exe")), true).unwrap_err();
        assert!(e.0.starts_with("Acceso denegado"));
    }

    #[test]
    fn enable_passes_xml_file_to_schtasks() {
        let seen = RefCell::new(vec![]);
        let run = |c: &[String]| {
            seen.borrow_mut().push(c.to_vec());
            Ok(CmdResult::default())
        };
        enable_with(&run, 5, Some(Path::new("/x/GPU.exe")), true).unwrap();
        let seen = seen.borrow();
        let c = &seen[0];
        assert_eq!(&c[..4], ["schtasks", "/Create", "/TN", TASK_NAME]);
        assert_eq!(c[4], "/XML");
        assert_eq!(c.last().unwrap(), "/F");
        assert_eq!(TASK_NAME, "GPU");
    }

    #[test]
    fn reads_command_back_from_task_xml() {
        let x = build_task_xml(r"C:\A&B\GPU.exe", "--startup", r"C:\A&B", "PC\\Ana", 20);
        assert_eq!(parse_task_command(&x).as_deref(), Some(r"C:\A&B\GPU.exe"));
        assert_eq!(
            parse_task_command("<Exec><Command>\"C:\\X\\GPU.exe\"</Command></Exec>").as_deref(),
            Some(r"C:\X\GPU.exe")
        );
        assert_eq!(parse_task_command("<Task></Task>"), None);
    }

    #[test]
    fn detects_a_task_pointing_to_a_missing_file() {
        let here = std::env::current_exe().unwrap();
        assert!(!task_is_broken(&here.display().to_string()));
        assert!(task_is_broken("/no/existe/GPU.exe"));
        assert!(task_is_broken("/carpeta/ñandú/GPU.exe"));
    }

    #[test]
    fn status_report_explains_a_broken_task() {
        let xml = build_task_xml(
            "/no/existe/GPU.exe",
            "--startup",
            "/no/existe",
            "PC\\Ana",
            20,
        );
        let fake = FakeSchtasks::new(&[(TASK_NAME, &xml)]);
        let run = fake.runner();
        let rep = status_report(&run, true);
        assert!(rep.contains("ACTIVADO"), "{rep}");
        assert!(
            rep.contains("/no/existe/GPU.exe") && rep.contains("NO EXISTE"),
            "{rep}"
        );
        assert!(rep.contains("Registro de arranque"), "{rep}");
    }

    #[test]
    fn legacy_task_is_migrated_and_old_removed() {
        let old_xml = build_task_xml(r"C:\Old\GPU-PY.exe", "--startup", r"C:\Old", "PC\\Ana", 20);
        let fake = FakeSchtasks::new(&[("GPU PY", &old_xml)]);
        let run = fake.runner();
        let msg = migrate_legacy_with(&run, true, Some(Path::new("/x/GPU.exe")))
            .unwrap()
            .expect("debe migrar");
        assert!(msg.contains("migrada"), "{msg}");
        let tasks = fake.tasks.borrow();
        assert!(!tasks.contains_key("GPU PY"));
        let new_xml = tasks.get(TASK_NAME).expect("debe existir la tarea nueva");
        assert!(
            new_xml.contains("<Command>/x/GPU.exe</Command>"),
            "{new_xml}"
        );
    }

    #[test]
    fn broken_task_is_repaired_automatically() {
        let xml = build_task_xml(
            "/no/existe/GPU.exe",
            "--startup",
            "/no/existe",
            "PC\\Ana",
            20,
        );
        let fake = FakeSchtasks::new(&[(TASK_NAME, &xml)]);
        let run = fake.runner();
        let msg = auto_migrate_or_repair_with(&run, true, Some(Path::new("/x/GPU.exe"))).unwrap();
        assert!(
            msg.as_ref().is_some_and(|m| m.contains("reparada")),
            "{msg:?}"
        );
        assert!(fake.tasks.borrow()[TASK_NAME].contains("<Command>/x/GPU.exe</Command>"));
    }

    #[test]
    fn task_pointing_to_another_existing_copy_is_updated() {
        let here = std::env::current_exe().unwrap();
        let other = std::env::temp_dir().join(format!("gpu_otro_{}.exe", std::process::id()));
        std::fs::write(&other, b"otra copia").unwrap();
        let old = other.display().to_string();
        let old_dir = other.parent().unwrap().display().to_string();
        let xml = build_task_xml(&old, "--startup", &old_dir, "PC\\Ana", 20);
        let fake = FakeSchtasks::new(&[(TASK_NAME, &xml)]);
        let run = fake.runner();
        let msg = auto_migrate_or_repair_with(&run, true, Some(&here)).unwrap();
        assert!(
            msg.as_ref().is_some_and(|m| m.contains("otra copia")),
            "{msg:?}"
        );
        let new_xml = fake.tasks.borrow()[TASK_NAME].clone();
        assert_eq!(
            parse_task_command(&new_xml).as_deref(),
            Some(here.to_string_lossy().as_ref())
        );
        let _ = std::fs::remove_file(&other);
    }

    #[test]
    fn disable_also_removes_legacy_task() {
        let xml = build_task_xml("/x/GPU.exe", "--startup", "/x", "PC\\Ana", 20);
        let fake = FakeSchtasks::new(&[(TASK_NAME, &xml), ("GPU PY", &xml)]);
        let run = fake.runner();
        disable_with(&run, true).unwrap();
        assert!(fake.tasks.borrow().is_empty());
    }

    #[test]
    fn unsupported_platform() {
        let run = |_: &[String]| Ok(CmdResult::default());
        assert!(enable_with(&run, 5, None, false).is_err());
        assert!(disable_with(&run, false).is_ok());
        assert!(
            auto_migrate_or_repair_with(&run, false, None)
                .unwrap()
                .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn current_user_prefers_sid() {
        let u = current_user();
        assert!(u.starts_with("S-1-"), "se esperaba un SID, llegó {u:?}");
    }
}
