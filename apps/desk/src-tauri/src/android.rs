//! Only the VPN service opens the Go runtime. The WebView process forwards JSON.
use anyhow::{Context, Result, ensure};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JByteArray, JObject, JString, JValue},
    sys::{jboolean, jstring},
};
use serde_json::{Value, json};
use std::{
    ffi::{CString, c_char},
    sync::{Arc, Mutex, OnceLock},
};
use tauri::{AppHandle, Emitter};
use vobo_core::{
    VoboCore,
    compiler::{ChannelUnit, Topology},
    engine::EngineAdapter,
    store::Store,
};
use vobo_proto::{CoreCommand, CoreReply};

static APP: OnceLock<AppHandle> = OnceLock::new();

#[tauri::command]
async fn core_command(app: AppHandle, command: CoreCommand) -> Result<Value, String> {
    // Start needs the VPN permission and foreground service; Stop only talks to it.
    let launch = matches!(&command, CoreCommand::Start)
        || matches!(&command, CoreCommand::Apply(c)
        if c.default_channel.enabled || c.residential_channels.iter().any(|r| r.enabled));
    tauri_plugin_vobo::request(&app, json!({"command":command}), launch).await
}
#[tauri::command]
async fn get_status(app: AppHandle) -> Result<Value, String> {
    let mut reply = core_command(app, CoreCommand::Status).await?;
    reply
        .get_mut("status")
        .map(Value::take)
        .context("VPN unavailable")
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn suggest_port(app: AppHandle) -> Result<u16, String> {
    let reply = tauri_plugin_vobo::request(&app, json!({"suggest":true}), false).await?;
    reply["port"]
        .as_u64()
        .map(|p| p as u16)
        .ok_or_else(|| "No available port".into())
}
#[tauri::command]
fn decode_qr(width: u32, height: u32, luma: Vec<u8>) -> Result<String, String> {
    crate::qr::decode_luma(width, height, &luma)
}
#[tauri::command]
async fn move_to_back(app: AppHandle) -> Result<(), String> {
    tauri_plugin_vobo::background(&app).await
}
#[tauri::mobile_entry_point]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_vobo::init())
        .setup(|app| {
            let _ = APP.set(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            core_command,
            get_status,
            suggest_port,
            decode_qr,
            move_to_back
        ])
        .run(tauri::generate_context!())
        .expect("Android host");
}

#[unsafe(no_mangle)]
extern "system" fn Java_io_vobo_bridge_VoboPlugin_nativeEvent(
    mut env: JNIEnv,
    _: JObject,
    body: JString,
) {
    if let Some(app) = APP.get()
        && let Ok(s) = env.get_string(&body)
        && let Ok(v) = serde_json::from_str::<Value>(&String::from(s))
    {
        for key in ["config", "status"] {
            if let Some(payload) = v.get(key) {
                let _ = app.emit(&format!("core-{key}"), payload);
            }
        }
    }
}

struct Service {
    vm: JavaVM,
    object: GlobalRef,
}
static SERVICE: Mutex<Option<Arc<Service>>> = Mutex::new(None);
fn service() -> Result<Arc<Service>> {
    SERVICE.lock().unwrap().clone().context("VPN detached")
}
extern "C" fn protect(fd: i32) -> i32 {
    let call = || -> Result<bool> {
        let s = service()?;
        let mut env = s.vm.attach_current_thread()?;
        Ok(env
            .call_method(&s.object, "protect", "(I)Z", &[JValue::Int(fd)])?
            .z()?)
    };
    i32::from(call().unwrap_or(false))
}
impl Service {
    fn send(&self, value: Value) -> Result<()> {
        let mut env = self.vm.attach_current_thread()?;
        env.with_local_frame(4, |env| -> Result<()> {
            let body = env.new_string(value.to_string())?;
            env.call_method(
                &self.object,
                "event",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&body)],
            )?;
            Ok(())
        })
    }
}

type ErrorPtr = *mut c_char;
type Apply = unsafe extern "C" fn(*const c_char) -> ErrorPtr;
struct Api {
    home: Apply,
    validate: Apply,
    reload: Apply,
    start: unsafe extern "C" fn(*const c_char, i32) -> ErrorPtr,
    stop: unsafe extern "C" fn(),
    free: unsafe extern "C" fn(ErrorPtr),
    _library: libloading::Library,
}
static API: OnceLock<Api> = OnceLock::new();
impl Api {
    fn load() -> Result<&'static Api> {
        // Serialized by the service worker. Never unload a running Go runtime.
        if let Some(api) = API.get() {
            return Ok(api);
        }
        // SAFETY: signatures match the c-shared header; the library stays pinned.
        unsafe {
            let lib = libloading::Library::new("libmihomo.so")?;
            let hook = lib
                .get::<unsafe extern "C" fn(extern "C" fn(i32) -> i32)>(b"VoboSetSocketProtect")?;
            hook(protect);
            let api = Api {
                home: *lib.get(b"VoboSetHomeDir")?,
                validate: *lib.get(b"VoboValidate")?,
                start: *lib.get(b"VoboStart")?,
                reload: *lib.get(b"VoboReload")?,
                stop: *lib.get(b"VoboStop")?,
                free: *lib.get(b"VoboFreeString")?,
                _library: lib,
            };
            Ok(API.get_or_init(|| api))
        }
    }
    fn check(&self, err: ErrorPtr) -> Result<()> {
        if !err.is_null() {
            // Parse errors may contain credentials; never forward the raw text.
            unsafe { (self.free)(err) };
            anyhow::bail!("Engine configuration failed")
        }
        Ok(())
    }
}
struct AndroidEngine {
    api: &'static Api,
    running: bool,
}
impl EngineAdapter for AndroidEngine {
    fn validate(&mut self, u: &ChannelUnit) -> Result<()> {
        let yaml = CString::new(u.yaml.as_str())?;
        self.api
            .check(unsafe { (self.api.validate)(yaml.as_ptr()) })
    }
    fn start(&mut self, u: &ChannelUnit) -> Result<()> {
        let yaml = CString::new(u.yaml.as_str())?;
        let s = service()?;
        let mut env = s.vm.attach_current_thread()?;
        let fd = env.call_method(&s.object, "openTun", "()I", &[])?.i()?;
        ensure!(fd > 0, "VPN permission required");
        self.running = true;
        if let Err(e) = self
            .api
            .check(unsafe { (self.api.start)(yaml.as_ptr(), fd) })
        {
            self.stop(&u.id)?;
            return Err(e);
        }
        Ok(())
    }
    fn reload(&mut self, _: &ChannelUnit, u: &ChannelUnit) -> Result<()> {
        let yaml = CString::new(u.yaml.as_str())?;
        self.api.check(unsafe { (self.api.reload)(yaml.as_ptr()) })
    }
    fn stop(&mut self, _: &str) -> Result<()> {
        if self.running {
            unsafe { (self.api.stop)() };
            self.running = false;
            let s = service()?;
            s.vm.attach_current_thread()?
                .call_method(&s.object, "closeTun", "()V", &[])?;
        }
        Ok(())
    }
    fn is_alive(&mut self, _: &str) -> bool {
        self.running
    }
}

struct Host {
    rt: tokio::runtime::Runtime,
    core: Arc<tokio::sync::Mutex<VoboCore<AndroidEngine>>>,
}
static HOST: Mutex<Option<Host>> = Mutex::new(None);
impl Host {
    fn open(env: &mut JNIEnv, object: JObject, path: JString, key: JByteArray) -> Result<Self> {
        let path: String = env.get_string(&path)?.into();
        let key = env
            .convert_byte_array(key)?
            .try_into()
            .ok()
            .context("Invalid key")?;
        let store = Store::encrypted(&path, key)?;
        let api = Api::load()?;
        let home = CString::new(path.as_str())?;
        api.check(unsafe { (api.home)(home.as_ptr()) })?;
        let mut core = VoboCore::new_with_runtime(
            store,
            AndroidEngine {
                api,
                running: false,
            },
            Topology::SingleInstance,
            &std::path::Path::new(&path).join("run"),
        )?;
        core.set_rule_baseline(std::path::Path::new(&path).join("assets"))?;
        let s = Arc::new(Service {
            vm: env.get_java_vm()?,
            object: env.new_global_ref(object)?,
        });
        *SERVICE.lock().unwrap() = Some(s.clone());
        let mut status = core.subscribe();
        let mut config = core.subscribe_config();
        let core = Arc::new(tokio::sync::Mutex::new(core));
        let rt = tokio::runtime::Runtime::new()?;
        let _guard = rt.enter();
        VoboCore::schedule(&core);
        let watched = Arc::downgrade(&core);
        rt.spawn(async move {
            let mut last = None;
            loop {
                let event = tokio::select! {
                    Ok(()) = status.changed() => {
                        let Some(core) = watched.upgrade() else { break };
                        let guard = core.lock().await;
                        let view = guard.display_status();
                        if last.as_ref() == Some(&view) { continue; }
                        last = Some(view.clone());
                        json!({"status":view})
                    },
                    Ok(()) = config.changed() => json!({"config":*config.borrow_and_update()}),
                    else=>break,
                };
                let _ = s.send(event);
            }
        });
        Ok(Self { rt, core })
    }
    fn request(&self, body: &str) -> Result<Value> {
        let req: Value = serde_json::from_str(body)?;
        self.rt.block_on(async {
            let mut core = self.core.lock().await;
            if req["suggest"] == true {
                let c = core.config();
                let port = (7898..=u16::MAX)
                    .find(|&p| {
                        p != c.default_channel.port
                            && !c.residential_channels.iter().any(|r| r.port == p)
                            && std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, p))
                                .is_ok()
                    })
                    .context("No port")?;
                return Ok(json!({"port":port}));
            }
            let mut command: CoreCommand = serde_json::from_value(req["command"].clone())?;
            // A tile stop/revocation must close the VPN even if persistence fails.
            // Keep the LKG intact, including the enabled residential channels.
            if matches!(command, CoreCommand::Stop) {
                core.stop()?;
            }
            if matches!(command, CoreCommand::Start)
                && !core.config().default_channel.enabled
                && !core.config().residential_channels.iter().any(|c| c.enabled)
            {
                let mut c = core.config().clone();
                ensure!(!c.subscriptions.is_empty(), "Missing subscription");
                c.default_channel.enabled = true;
                command = CoreCommand::Apply(Box::new(c));
            }
            if matches!(command, CoreCommand::GetConfig | CoreCommand::Stop) {
                let mut config = core.config().clone();
                if !core.engine_mut().running {
                    config.default_channel.enabled = false;
                    for ch in &mut config.residential_channels {
                        ch.enabled = false;
                    }
                }
                let view = json!({"config":config});
                if matches!(command, CoreCommand::Stop) {
                    service()?.send(view.clone())?;
                }
                return Ok(view);
            }
            if matches!(command, CoreCommand::Status) {
                return Ok(json!({"status":core.display_status()}));
            }
            if let CoreCommand::Apply(c) = &mut command {
                c.default_channel.take_system_proxy = false;
            }
            let start_if_stopped = matches!(
                &command,
                CoreCommand::Apply(c)
                    if c.default_channel.enabled
                        || c.residential_channels.iter().any(|r| r.enabled)
            );
            let mut resume = matches!(command, CoreCommand::Start);
            let reply = core.execute(command).await?;
            if start_if_stopped
                && !matches!(reply, CoreReply::Error(_))
                && core.status().state == vobo_proto::RunState::Stopped
            {
                if let CoreReply::Error(e) = core.execute(CoreCommand::Start).await? {
                    anyhow::bail!(e);
                }
                resume = true;
            }
            if resume {
                service()?.send(json!({"config":core.config()}))?;
            }
            Ok(serde_json::to_value(reply)?)
        })
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_io_vobo_bridge_VoboVpn_nativeInit(
    mut env: JNIEnv,
    object: JObject,
    path: JString,
    key: JByteArray,
) -> jboolean {
    let mut host = HOST.lock().unwrap();
    *host = Host::open(&mut env, object, path, key).ok();
    host.is_some().into()
}
#[unsafe(no_mangle)]
extern "system" fn Java_io_vobo_bridge_VoboVpn_nativeRequest(
    mut env: JNIEnv,
    _: JObject,
    body: JString,
) -> jstring {
    let result = (|| -> Result<Value> {
        let text: String = env.get_string(&body)?.into();
        HOST.lock()
            .unwrap()
            .as_ref()
            .context("Not initialized")?
            .request(&text)
    })()
    .unwrap_or_else(|_| json!(CoreReply::Error("VPN request failed".into())));
    env.new_string(result.to_string())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}
#[unsafe(no_mangle)]
extern "system" fn Java_io_vobo_bridge_VoboVpn_nativeDrop(_: JNIEnv, _: JObject) {
    if let Some(host) = HOST.lock().unwrap().take() {
        let _ = host.core.blocking_lock().stop();
        host.rt.shutdown_background();
    }
    SERVICE.lock().unwrap().take();
}
