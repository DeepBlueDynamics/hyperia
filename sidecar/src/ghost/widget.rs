//! WidgetStore — backs the `tool_mount` / `tool_mount_update` SSE events and
//! Tier 3 full-pane `/api/ghost/widget/{id}/page` hosting with per-widget data,
//! live updates, action queues, and opt-in agent-readable state.
//!
//! Security posture:
//!   * Data access is allowlisted by `exposes` (403 otherwise).
//!   * Actions are allowlisted by `permits` (403 otherwise) and queued for the
//!     agent's next turn (never auto-executed).
//!   * Mounted widgets are **eyes-off by default** (`agent_readable = false`):
//!     `GET /api/ghost/widget/:id/state` returns 403 unless the mount explicitly
//!     opted into `agent_readable: true`.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Server-generated identifier for a mounted widget. Format: `"m-<hex-ts><counter>"`.
pub type MountId = String;

/// An action queued by a widget for the agent's next turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetAction {
    pub action: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

/// Per-mount metadata kept for permission checks + audit logging.
#[derive(Debug, Clone, Serialize)]
pub struct MountMeta {
    pub name: String,
    pub exposes: Vec<String>,
    pub permits: Vec<String>,
    pub srcdoc_hash: String,
    pub created_ts: u64,
    /// Target presentation surface: `"inline"` | `"pane"` | `"sticky"`.
    pub surface: String,
    /// Eyes-off by default (`false`). When `true`, Ghost may read reported widget state.
    pub agent_readable: bool,
    /// Monotonic data version incremented on every `update_data` push.
    pub data_version: u64,
}

/// Errors returned by WidgetStore. The HTTP handler maps these to status codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetError {
    /// Mount id unknown or already dismissed.
    NotFound,
    /// Data key requested isn't in the mount's `exposes` allowlist.
    KeyNotExposed,
    /// Action name requested isn't in the mount's `permits` allowlist.
    ActionNotPermitted,
    /// Widget was mounted eyes-off (`agent_readable == false`).
    NotReadable,
}

impl WidgetError {
    pub fn status_code(&self) -> u16 {
        match self {
            WidgetError::NotFound => 404,
            WidgetError::KeyNotExposed
            | WidgetError::ActionNotPermitted
            | WidgetError::NotReadable => 403,
        }
    }
}

impl std::fmt::Display for WidgetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WidgetError::NotFound => write!(f, "widget not found"),
            WidgetError::KeyNotExposed => write!(f, "data key not in exposes allowlist"),
            WidgetError::ActionNotPermitted => write!(f, "action not in permits allowlist"),
            WidgetError::NotReadable => write!(f, "widget is eyes-off (agent_readable=false)"),
        }
    }
}

pub struct WidgetStore {
    data: Mutex<HashMap<MountId, HashMap<String, serde_json::Value>>>,
    actions: Mutex<HashMap<MountId, Vec<WidgetAction>>>,
    meta: Mutex<HashMap<MountId, MountMeta>>,
    srcdocs: Mutex<HashMap<MountId, String>>,
    reported_state: Mutex<HashMap<MountId, serde_json::Value>>,
    counter: AtomicU64,
}

impl Default for WidgetStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Inject `window.__mount_id__`, `window.hyperiaWidget`, and an opaque-origin
/// `fetch('/api/ghost/widget/...')` `postMessage` bridge into widget HTML so
/// widgets work identically inside `sandbox="allow-scripts"` `srcdoc` iframes
/// AND inside standalone Tier 3 Hyperia `WebPane` pages.
pub fn inject_widget_bridge(mount_id: &str, srcdoc: &str) -> String {
    inject_widget_bridge_with_title(mount_id, None, srcdoc)
}

fn escape_html_title(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn inject_widget_bridge_with_title(mount_id: &str, title: Option<&str>, srcdoc: &str) -> String {
    let id_json = serde_json::to_string(mount_id).unwrap_or_else(|_| "\"\"".into());
    let title_tag = match title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) if !srcdoc.to_ascii_lowercase().contains("<title") => {
            format!("<title>{}</title>", escape_html_title(t))
        }
        _ => String::new(),
    };
    let bridge_script = format!(
        r#"<script>(function(){{
var ID={id_json};
window.__mount_id__=ID;
var listeners=[];
var pending={{}};
var seq=0;
var isOpaque=(window.origin==='null'||!window.location||window.location.protocol==='about:');
function postReq(op,payload){{
  return new Promise(function(resolve,reject){{
    var reqId='hw-'+(++seq)+'-'+Date.now().toString(36);
    var timer=setTimeout(function(){{delete pending[reqId];reject(new Error('widget bridge timeout'));}},8000);
    pending[reqId]={{resolve:function(v){{clearTimeout(timer);resolve(v);}},reject:function(e){{clearTimeout(timer);reject(e);}}}};
    try{{window.parent.postMessage({{type:'hyperia:widget:req',reqId:reqId,mountId:ID,op:op,payload:payload||{{}}}},'*');}}
    catch(e){{clearTimeout(timer);delete pending[reqId];reject(e);}}
  }});
}}
window.addEventListener('message',function(ev){{
  var d=ev&&ev.data;
  if(!d||typeof d!=='object')return;
  if(d.type==='hyperia:widget:res'&&d.reqId&&pending[d.reqId]){{
    var p=pending[d.reqId];delete pending[d.reqId];
    if(d.ok)p.resolve(d.result);else p.reject(new Error(d.error||'widget request failed'));
  }}else if(d.type==='hyperia:widget:update'&&(!d.id||d.id===ID)){{
    for(var i=0;i<listeners.length;i++){{try{{listeners[i](d.data,d.version);}}catch(_){{}}}}
  }}
}});
var api={{
  id:ID,
  getData:function(key){{
    if(isOpaque)return postReq('getData',{{key:String(key||'')}});
    return fetch('/api/ghost/widget/'+encodeURIComponent(ID)+'/data?key='+encodeURIComponent(String(key||''))).then(function(r){{return r.json();}}).then(function(j){{if(!j.ok)throw new Error(j.error||'getData failed');return j.value;}});
  }},
  getAllData:function(){{
    if(isOpaque)return postReq('getAllData',{{}});
    return fetch('/api/ghost/widget/'+encodeURIComponent(ID)+'/all').then(function(r){{return r.json();}}).then(function(j){{if(!j.ok)throw new Error(j.error||'getAllData failed');return j;}});
  }},
  sendAction:function(action,args){{
    if(isOpaque)return postReq('action',{{action:String(action||''),args:args===undefined?null:args}});
    return fetch('/api/ghost/widget/'+encodeURIComponent(ID)+'/action',{{method:'POST',headers:{{'Content-Type':'application/json'}},body:JSON.stringify({{action:String(action||''),args:args===undefined?null:args}})}}).then(function(r){{return r.json();}}).then(function(j){{if(!j.ok)throw new Error(j.error||'action failed');return j;}});
  }},
  reportState:function(state){{
    if(isOpaque)return postReq('state',{{state:state===undefined?null:state}});
    return fetch('/api/ghost/widget/'+encodeURIComponent(ID)+'/state',{{method:'POST',headers:{{'Content-Type':'application/json'}},body:JSON.stringify({{state:state===undefined?null:state}})}}).then(function(r){{return r.json();}});
  }},
  onUpdate:function(fn){{
    if(typeof fn==='function')listeners.push(fn);
    if(!isOpaque&&listeners.length===1){{
      var lastVer=0;
      setInterval(function(){{
        api.getAllData().then(function(res){{
          if(res&&res.version>lastVer){{
            lastVer=res.version;
            for(var i=0;i<listeners.length;i++){{try{{listeners[i](res.data,res.version);}}catch(_){{}}}}
          }}
        }}).catch(function(){{}});
      }},1500);
    }}
  }}
}};
window.hyperiaWidget=api;
if(isOpaque&&typeof window.fetch==='function'){{
  var origFetch=window.fetch.bind(window);
  window.fetch=function(input,init){{
    var url=typeof input==='string'?input:(input&&input.url?input.url:'');
    var m=url.match(/\/api\/ghost\/widget\/([^/?#]+)\/(data|action|state|all)(\?.*)?$/);
    if(!m)return origFetch(input,init);
    var kind=m[2],qs=m[3]||'';
    var mkResp=function(status,obj){{
      return new Response(JSON.stringify(obj),{{status:status,headers:{{'Content-Type':'application/json'}}}});
    }};
    if(kind==='data'){{
      var sp=new URLSearchParams(qs);
      return api.getData(sp.get('key')||'').then(function(v){{return mkResp(200,{{ok:true,value:v}});}},function(e){{return mkResp(403,{{ok:false,error:String(e.message||e)}});}});
    }}
    if(kind==='all'){{
      return api.getAllData().then(function(res){{return mkResp(200,res);}},function(e){{return mkResp(404,{{ok:false,error:String(e.message||e)}});}});
    }}
    var body={{}};
    try{{if(init&&typeof init.body==='string')body=JSON.parse(init.body);}}catch(_){{}}
    if(kind==='action'){{
      return api.sendAction(body.action,body.args).then(function(res){{return mkResp(202,res||{{ok:true}});}},function(e){{return mkResp(403,{{ok:false,error:String(e.message||e)}});}});
    }}
    if(kind==='state'){{
      return api.reportState(body.state).then(function(res){{return mkResp(200,res||{{ok:true}});}},function(e){{return mkResp(403,{{ok:false,error:String(e.message||e)}});}});
    }}
    return origFetch(input,init);
  }};
}}
}})();</script>"#
    );

    let injection = format!("{title_tag}{bridge_script}");
    let lower = srcdoc.to_ascii_lowercase();
    if let Some(pos) = lower.find("<head>") {
        let insert_at = pos + "<head>".len();
        let mut out = String::with_capacity(srcdoc.len() + injection.len());
        out.push_str(&srcdoc[..insert_at]);
        out.push_str(&injection);
        out.push_str(&srcdoc[insert_at..]);
        return out;
    }
    if let Some(pos) = lower.find("<body>") {
        let insert_at = pos + "<body>".len();
        let mut out = String::with_capacity(srcdoc.len() + injection.len());
        out.push_str(&srcdoc[..insert_at]);
        out.push_str(&injection);
        out.push_str(&srcdoc[insert_at..]);
        return out;
    }
    format!("<!doctype html><html><head>{injection}</head><body>{srcdoc}</body></html>")
}
fn normalize_surface(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sticky" | "float" | "floating" => "sticky".into(),
        "split" => "split".into(),
        // HTML/Web apps never stack above the Hyperia chat pane; legacy
        // "inline" requests promote cleanly to a dedicated WebPane tab.
        _ => "pane".into(),
    }
}

impl WidgetStore {
    pub fn new() -> Self {
        Self {
            data: Mutex::new(HashMap::new()),
            actions: Mutex::new(HashMap::new()),
            meta: Mutex::new(HashMap::new()),
            srcdocs: Mutex::new(HashMap::new()),
            reported_state: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
        }
    }

    /// Mount a new widget with default options (`surface = "pane"`, `agent_readable = false`).
    pub fn mount(
        &self,
        name: String,
        srcdoc: &str,
        data: HashMap<String, serde_json::Value>,
        exposes: Vec<String>,
        permits: Vec<String>,
    ) -> MountId {
        self.mount_with_options(name, srcdoc, data, exposes, permits, "pane", false)
    }

    /// Mount a new widget with explicit presentation surface and eyes-off opt-in flag.
    pub fn mount_with_options(
        &self,
        name: String,
        srcdoc: &str,
        data: HashMap<String, serde_json::Value>,
        exposes: Vec<String>,
        permits: Vec<String>,
        surface: &str,
        agent_readable: bool,
    ) -> MountId {
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let id: MountId = format!("m-{:x}{:04x}", now_nanos, n & 0xffff);

        let mut h = DefaultHasher::new();
        srcdoc.hash(&mut h);
        let srcdoc_hash = format!("{:016x}", h.finish());

        let meta = MountMeta {
            name,
            exposes,
            permits,
            srcdoc_hash,
            created_ts: now_nanos / 1_000_000_000,
            surface: normalize_surface(surface),
            agent_readable,
            data_version: 1,
        };

        self.data.lock().unwrap().insert(id.clone(), data);
        self.actions.lock().unwrap().insert(id.clone(), Vec::new());
        self.meta.lock().unwrap().insert(id.clone(), meta);
        self.srcdocs.lock().unwrap().insert(id.clone(), srcdoc.to_string());

        id
    }

    /// Update stashed data keys for an existing mounted widget (live `agent → widget` push).
    /// Returns the new monotonic `data_version` and full exposed data snapshot.
    pub fn update_data(
        &self,
        id: &str,
        patch: HashMap<String, serde_json::Value>,
        also_expose: bool,
    ) -> Result<(u64, serde_json::Value), WidgetError> {
        let (version, exposes) = {
            let mut meta = self.meta.lock().unwrap();
            let m = meta.get_mut(id).ok_or(WidgetError::NotFound)?;
            if also_expose {
                for k in patch.keys() {
                    if !m.exposes.iter().any(|e| e == k) {
                        m.exposes.push(k.clone());
                    }
                }
            }
            m.data_version += 1;
            (m.data_version, m.exposes.clone())
        };
        let mut data = self.data.lock().unwrap();
        let bucket = data.get_mut(id).ok_or(WidgetError::NotFound)?;
        for (k, v) in patch {
            bucket.insert(k, v);
        }
        let mut exposed_map = serde_json::Map::new();
        for key in exposes {
            let v = bucket.get(&key).cloned().unwrap_or(serde_json::Value::Null);
            exposed_map.insert(key, v);
        }
        Ok((version, serde_json::Value::Object(exposed_map)))
    }

    /// Read a single data key. `NotFound` if id unknown; `KeyNotExposed` if key
    /// outside the mount's allowlist.
    pub fn get_data(&self, id: &str, key: &str) -> Result<serde_json::Value, WidgetError> {
        let allowed = {
            let meta = self.meta.lock().unwrap();
            let m = meta.get(id).ok_or(WidgetError::NotFound)?;
            m.exposes.iter().any(|e| e == key)
        };
        if !allowed {
            return Err(WidgetError::KeyNotExposed);
        }
        let data = self.data.lock().unwrap();
        let bucket = data.get(id).ok_or(WidgetError::NotFound)?;
        Ok(bucket.get(key).cloned().unwrap_or(serde_json::Value::Null))
    }

    /// Read all exposed keys + current `data_version` for a widget.
    pub fn get_all_exposed_data(&self, id: &str) -> Result<(u64, serde_json::Value), WidgetError> {
        let (version, exposes) = {
            let meta = self.meta.lock().unwrap();
            let m = meta.get(id).ok_or(WidgetError::NotFound)?;
            (m.data_version, m.exposes.clone())
        };
        let data = self.data.lock().unwrap();
        let bucket = data.get(id).ok_or(WidgetError::NotFound)?;
        let mut out = serde_json::Map::new();
        for key in exposes {
            out.insert(key.clone(), bucket.get(&key).cloned().unwrap_or(serde_json::Value::Null));
        }
        Ok((version, serde_json::Value::Object(out)))
    }

    /// Widget reports structured state back to the store.
    pub fn set_state(&self, id: &str, state: serde_json::Value) -> Result<(), WidgetError> {
        if !self.meta.lock().unwrap().contains_key(id) {
            return Err(WidgetError::NotFound);
        }
        self.reported_state.lock().unwrap().insert(id.to_string(), state);
        Ok(())
    }

    /// Read widget's reported state — strictly denied unless `agent_readable == true`.
    pub fn get_state(&self, id: &str) -> Result<serde_json::Value, WidgetError> {
        let readable = {
            let meta = self.meta.lock().unwrap();
            let m = meta.get(id).ok_or(WidgetError::NotFound)?;
            m.agent_readable
        };
        if !readable {
            return Err(WidgetError::NotReadable);
        }
        Ok(self
            .reported_state
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or(serde_json::Value::Null))
    }

    /// Render the widget HTML with the `window.hyperiaWidget` + `fetch` bridge injected.
    /// Render the widget HTML with the `window.hyperiaWidget` + `fetch` bridge and `<title>` injected.
    pub fn render_page_html(&self, id: &str) -> Option<String> {
        let srcdoc = self.srcdocs.lock().unwrap().get(id)?.clone();
        let title = self.meta.lock().unwrap().get(id).map(|m| m.name.clone());
        Some(inject_widget_bridge_with_title(id, title.as_deref(), &srcdoc))
    }
    /// Queue an action for the next agent turn. `NotFound` if id unknown;
    /// `ActionNotPermitted` if the action name isn't in the mount's allowlist.
    pub fn queue_action(&self, id: &str, action: WidgetAction) -> Result<(), WidgetError> {
        let permitted = {
            let meta = self.meta.lock().unwrap();
            let m = meta.get(id).ok_or(WidgetError::NotFound)?;
            m.permits.iter().any(|p| p == &action.action)
        };
        if !permitted {
            return Err(WidgetError::ActionNotPermitted);
        }
        let mut actions = self.actions.lock().unwrap();
        actions.entry(id.to_string()).or_default().push(action);
        Ok(())
    }

    /// Drain all queued actions across all mounts.
    pub fn drain_actions(&self) -> Vec<(MountId, WidgetAction)> {
        let mut actions = self.actions.lock().unwrap();
        let mut out = Vec::new();
        for (id, queue) in actions.iter_mut() {
            for action in queue.drain(..) {
                out.push((id.clone(), action));
            }
        }
        out
    }

    /// Read mount metadata.
    pub fn meta(&self, id: &str) -> Option<MountMeta> {
        self.meta.lock().unwrap().get(id).cloned()
    }

    /// List all currently active mounts.
    pub fn list_mounts(&self) -> Vec<(MountId, MountMeta)> {
        let meta = self.meta.lock().unwrap();
        let mut items: Vec<(MountId, MountMeta)> = meta.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        items.sort_by(|a, b| b.1.created_ts.cmp(&a.1.created_ts));
        items
    }

    /// Drop all state for a widget.
    pub fn dismiss(&self, id: &str) {
        self.data.lock().unwrap().remove(id);
        self.actions.lock().unwrap().remove(id);
        self.meta.lock().unwrap().remove(id);
        self.srcdocs.lock().unwrap().remove(id);
        self.reported_state.lock().unwrap().remove(id);
    }

    /// Snapshot of mount count, exposed for debug / `/api/ghost/status`.
    pub fn live_mount_count(&self) -> usize {
        self.meta.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_data(pairs: &[(&str, serde_json::Value)]) -> HashMap<String, serde_json::Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn mount_returns_unique_ids() {
        let s = WidgetStore::new();
        let a = s.mount("a".into(), "doc", HashMap::new(), vec![], vec![]);
        let b = s.mount("b".into(), "doc", HashMap::new(), vec![], vec![]);
        assert_ne!(a, b, "consecutive mounts must produce distinct ids");
        assert!(a.starts_with("m-"), "id should be prefixed with 'm-'");
    }

    #[test]
    fn get_data_returns_stashed_value() {
        let s = WidgetStore::new();
        let id = s.mount(
            "echo".into(),
            "<!doctype html>...",
            make_data(&[("msg", serde_json::json!("hi"))]),
            vec!["msg".into()],
            vec![],
        );
        let v = s.get_data(&id, "msg").expect("exposed key should resolve");
        assert_eq!(v, serde_json::json!("hi"));
    }

    #[test]
    fn get_data_rejects_key_outside_exposes() {
        let s = WidgetStore::new();
        let id = s.mount(
            "echo".into(),
            "doc",
            make_data(&[("public", serde_json::json!("ok"))]),
            vec!["public".into()],
            vec![],
        );
        let err = s.get_data(&id, "secret").expect_err("non-exposed key should error");
        assert_eq!(err, WidgetError::KeyNotExposed);
        assert_eq!(err.status_code(), 403);
    }

    #[test]
    fn get_data_returns_not_found_for_unknown_id() {
        let s = WidgetStore::new();
        let err = s.get_data("m-fake", "anything").expect_err("unknown id should error");
        assert_eq!(err, WidgetError::NotFound);
        assert_eq!(err.status_code(), 404);
    }

    #[test]
    fn get_data_for_exposed_but_unwritten_key_returns_null() {
        let s = WidgetStore::new();
        let id = s.mount(
            "x".into(),
            "doc",
            HashMap::new(),
            vec!["empty".into()],
            vec![],
        );
        assert_eq!(s.get_data(&id, "empty").unwrap(), serde_json::Value::Null);
    }

    #[test]
    fn queue_and_drain_actions_preserves_fifo() {
        let s = WidgetStore::new();
        let id = s.mount(
            "x".into(),
            "doc",
            HashMap::new(),
            vec![],
            vec!["a".into(), "b".into()],
        );
        s.queue_action(&id, WidgetAction { action: "a".into(), args: serde_json::json!({"i": 1}) }).unwrap();
        s.queue_action(&id, WidgetAction { action: "b".into(), args: serde_json::json!({"i": 2}) }).unwrap();
        s.queue_action(&id, WidgetAction { action: "a".into(), args: serde_json::json!({"i": 3}) }).unwrap();
        let drained = s.drain_actions();
        assert_eq!(drained.len(), 3);
        let names: Vec<&str> = drained.iter().map(|(_, a)| a.action.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "a"], "FIFO order within the mount");
        let drained_again = s.drain_actions();
        assert!(drained_again.is_empty(), "drain should consume the queue");
    }

    #[test]
    fn queue_action_rejects_outside_permits() {
        let s = WidgetStore::new();
        let id = s.mount(
            "x".into(),
            "doc",
            HashMap::new(),
            vec![],
            vec!["save_artifact".into()],
        );
        let err = s
            .queue_action(&id, WidgetAction { action: "rm_rf".into(), args: serde_json::Value::Null })
            .expect_err("non-permitted action should error");
        assert_eq!(err, WidgetError::ActionNotPermitted);
        assert_eq!(err.status_code(), 403);
        assert!(s.drain_actions().is_empty());
    }

    #[test]
    fn queue_action_not_found_for_unknown_id() {
        let s = WidgetStore::new();
        let err = s
            .queue_action("m-ghost", WidgetAction { action: "x".into(), args: serde_json::Value::Null })
            .expect_err("unknown id should error");
        assert_eq!(err, WidgetError::NotFound);
    }

    #[test]
    fn dismiss_removes_state() {
        let s = WidgetStore::new();
        let id = s.mount(
            "x".into(),
            "doc",
            make_data(&[("msg", serde_json::json!("hi"))]),
            vec!["msg".into()],
            vec!["go".into()],
        );
        assert!(s.get_data(&id, "msg").is_ok());
        s.dismiss(&id);
        assert_eq!(s.get_data(&id, "msg").unwrap_err(), WidgetError::NotFound);
        assert_eq!(
            s.queue_action(&id, WidgetAction { action: "go".into(), args: serde_json::Value::Null })
                .unwrap_err(),
            WidgetError::NotFound
        );
    }

    #[test]
    fn meta_records_srcdoc_hash() {
        let s = WidgetStore::new();
        let id_a = s.mount("x".into(), "alpha", HashMap::new(), vec![], vec![]);
        let id_b = s.mount("x".into(), "beta", HashMap::new(), vec![], vec![]);
        let meta_a = s.meta(&id_a).unwrap();
        let meta_b = s.meta(&id_b).unwrap();
        assert_ne!(meta_a.srcdoc_hash, meta_b.srcdoc_hash);
        let mut h = DefaultHasher::new();
        "alpha".hash(&mut h);
        assert_eq!(meta_a.srcdoc_hash, format!("{:016x}", h.finish()));
    }

    #[test]
    fn live_mount_count_tracks_dismiss() {
        let s = WidgetStore::new();
        assert_eq!(s.live_mount_count(), 0);
        let id = s.mount("x".into(), "doc", HashMap::new(), vec![], vec![]);
        assert_eq!(s.live_mount_count(), 1);
        let _ = s.mount("y".into(), "doc", HashMap::new(), vec![], vec![]);
        assert_eq!(s.live_mount_count(), 2);
        s.dismiss(&id);
        assert_eq!(s.live_mount_count(), 1);
    }

    #[test]
    fn update_data_bumps_version_and_exposes_keys() {
        let s = WidgetStore::new();
        let id = s.mount_with_options(
            "monitor".into(),
            "<html><head></head><body>ok</body></html>",
            make_data(&[("cpu", serde_json::json!(12.0))]),
            vec!["cpu".into()],
            vec!["refresh".into()],
            "pane",
            false,
        );
        let (ver, all) = s
            .update_data(&id, make_data(&[("cpu", serde_json::json!(48.5)), ("mem", serde_json::json!(60))]), true)
            .unwrap();
        assert_eq!(ver, 2);
        assert_eq!(all["cpu"], serde_json::json!(48.5));
        assert_eq!(all["mem"], serde_json::json!(60));
        assert_eq!(s.meta(&id).unwrap().surface, "pane");
        let html = s.render_page_html(&id).unwrap();
        assert!(html.contains("window.hyperiaWidget"));
        assert!(html.contains(&id));
        assert!(html.contains("<title>monitor</title>"));
    }
    #[test]
    fn eyes_off_blocks_state_read_unless_opted_in() {
        let s = WidgetStore::new();
        let hidden = s.mount("secret".into(), "<p>x</p>", HashMap::new(), vec![], vec![]);
        s.set_state(&hidden, serde_json::json!({"cursor": 1})).unwrap();
        let err = s.get_state(&hidden).unwrap_err();
        assert_eq!(err, WidgetError::NotReadable);
        assert_eq!(err.status_code(), 403);

        let readable = s.mount_with_options(
            "editor".into(),
            "<p>y</p>",
            HashMap::new(),
            vec![],
            vec![],
            "pane",
            true,
        );
        s.set_state(&readable, serde_json::json!({"line": 42})).unwrap();
        assert_eq!(s.get_state(&readable).unwrap(), serde_json::json!({"line": 42}));
    }

    #[test]
    fn html_mounts_never_stack_inline_above_chat() {
        assert_eq!(normalize_surface(""), "pane");
        assert_eq!(normalize_surface("inline"), "pane");
        assert_eq!(normalize_surface("pane"), "pane");
        assert_eq!(normalize_surface("split"), "split");
        assert_eq!(normalize_surface("sticky"), "sticky");
        let s = WidgetStore::new();
        let id = s.mount("clock".into(), "<p>12:00</p>", HashMap::new(), vec![], vec![]);
        assert_eq!(s.meta(&id).unwrap().surface, "pane");
    }
}
