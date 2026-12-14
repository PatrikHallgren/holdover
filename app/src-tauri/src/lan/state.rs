//! Typed LAN UI state (`LanMode`, `LanView`) and status serialization.

use std::sync::Mutex;

use holdover_lan::DEFAULT_PORT;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LanMode {
    #[default]
    Idle,
    Listen,
    Pair,
    Paired,
    Joining,
    Preview,
    Done,
}

impl LanMode {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listen => "listen",
            Self::Pair => "pair",
            Self::Paired => "paired",
            Self::Joining => "joining",
            Self::Preview => "preview",
            Self::Done => "done",
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct LanView {
    pub(super) mode: LanMode,
    pub(super) offer_url: String,
    pub(super) offer_svg: String,
    pub(super) expires: u64,
    pub(super) port: u16,
    pub(super) pending_name: String,
    pub(super) pending_fp: String,
    pub(super) message: String,
    pub(super) code: String,
    pub(super) detail: String,
    pub(super) preview: Option<Value>,
}

impl LanView {
    pub(super) fn is_listening(&self) -> bool {
        self.mode == LanMode::Listen && self.port == DEFAULT_PORT
    }

    pub(super) fn is_sync_active(&self) -> bool {
        self.mode == LanMode::Preview
            || matches!(
                self.message.as_str(),
                "sync-reaching" | "sync-applying" | "sync-serving"
            )
    }

    pub(super) fn clear_pair_fields(&mut self) {
        self.offer_svg.clear();
        self.offer_url.clear();
        self.pending_name.clear();
        self.pending_fp.clear();
        self.code.clear();
        self.detail.clear();
        self.message.clear();
    }

    pub(super) fn fail_visible(&mut self, code: &str, detail: &str) {
        if self.mode != LanMode::Listen && self.mode != LanMode::Pair {
            self.mode = LanMode::Idle;
        }
        self.message.clear();
        self.preview = None;
        self.code = code.to_string();
        self.detail = detail.to_string();
    }

    pub(super) fn to_status_json(
        &self,
        name: &str,
        peers: &Value,
        tails: &[String],
        ipv6: bool,
    ) -> Value {
        json!({
            "mode": self.mode.as_str(),
            "offer_url": self.offer_url,
            "offer_svg": self.offer_svg,
            "expires": self.expires,
            "port": self.port,
            "pending_name": self.pending_name,
            "pending_fingerprint": self.pending_fp,
            "message": self.message,
            "code": self.code,
            "detail": self.detail,
            "preview": self.preview,
            "name": name,
            "peers": peers,
            "tailscale": tails,
            "tailscale_ipv6": ipv6,
            "listen_port": DEFAULT_PORT,
            "listening": self.is_listening(),
        })
    }
}

pub(super) fn show_sync_error(shared: &Mutex<LanView>, code: &str, detail: &str) {
    if let Ok(mut view) = shared.lock() {
        if view.mode == LanMode::Preview {
            return;
        }
        if view.mode != LanMode::Listen && view.mode != LanMode::Pair {
            view.mode = LanMode::Idle;
        }
        view.message.clear();
        view.preview = None;
        view.code = code.to_string();
        view.detail = detail.chars().take(200).collect();
    }
}
