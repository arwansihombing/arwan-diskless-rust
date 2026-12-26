//! Individual network component lifecycle controller (Start / Stop / Restart)
//! without ever stopping the master `ArwanDisklessService`.

use crate::clients::RegistryStore;
use crate::dhcp::{self, DhcpMetrics};
use crate::http::{self, HttpMetrics};
use crate::iscsi::{self, IscsiMetrics};
use crate::logger;
use crate::net_detect::DetectedNic;
use crate::tftp::{self, TftpMetrics};
use crate::writeback::WritebackMetrics;
use arwan_shared::{ComponentAction, ComponentKind, ServerConfig, ServiceStatus};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use tokio::sync::{watch, Mutex, RwLock};
use tokio::task::JoinHandle;

struct RunningHandle {
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct ComponentController {
    handles: Mutex<HashMap<ComponentKind, RunningHandle>>,
    status: Arc<RwLock<ServiceStatus>>,
    registry: Arc<RwLock<RegistryStore>>,
    agent_token: String,
    config: Arc<ServerConfig>,
    nics: Vec<DetectedNic>,
    server_ip: Ipv4Addr,
    dhcp_metrics: Arc<DhcpMetrics>,
    tftp_metrics: Arc<TftpMetrics>,
    http_metrics: Arc<HttpMetrics>,
    iscsi_metrics: Arc<IscsiMetrics>,
    wb_metrics: Arc<WritebackMetrics>,
    echo_stdout: bool,
}

impl ComponentController {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        status: Arc<RwLock<ServiceStatus>>,
        registry: Arc<RwLock<RegistryStore>>,
        agent_token: String,
        config: Arc<ServerConfig>,
        nics: Vec<DetectedNic>,
        server_ip: Ipv4Addr,
        dhcp_metrics: Arc<DhcpMetrics>,
        tftp_metrics: Arc<TftpMetrics>,
        http_metrics: Arc<HttpMetrics>,
        iscsi_metrics: Arc<IscsiMetrics>,
        wb_metrics: Arc<WritebackMetrics>,
        echo_stdout: bool,
    ) -> Self {
        Self {
            handles: Mutex::new(HashMap::new()),
            status,
            registry,
            agent_token,
            config,
            nics,
            server_ip,
            dhcp_metrics,
            tftp_metrics,
            http_metrics,
            iscsi_metrics,
            wb_metrics,
            echo_stdout,
        }
    }

    async fn set_state(&self, kind: ComponentKind, running: bool, state: &str, detail: &str) {
        let mut st = self.status.write().await;
        if let Some(c) = st.components.iter_mut().find(|x| x.kind == kind) {
            c.running = running;
            c.state = state.to_string();
            c.detail = detail.to_string();
        }
    }

    pub async fn start_component(&self, kind: ComponentKind) -> Result<String, String> {
        let mut map = self.handles.lock().await;
        if map.contains_key(&kind) {
            return Ok(format!("{} sudah berjalan", kind.display_name()));
        }

        let (tx, rx) = watch::channel(false);
        let status = Arc::clone(&self.status);
        let cfg = Arc::clone(&self.config);
        let echo = self.echo_stdout;
        let server_ip = self.server_ip;

        let task = match kind {
            ComponentKind::Dhcp => {
                let nics = self.nics.clone();
                let metrics = Arc::clone(&self.dhcp_metrics);
                self.set_state(
                    kind,
                    true,
                    "Running",
                    &format!("mode={:?} | next-server={}", cfg.dhcp_mode, server_ip),
                )
                .await;
                tokio::spawn(async move {
                    if let Err(e) = dhcp::run_dhcp_server(cfg, nics, server_ip, metrics, rx, echo).await {
                        logger::error(&format!("DHCP server error: {}", e), echo);
                        let mut st = status.write().await;
                        if let Some(c) = st.components.iter_mut().find(|x| x.kind == kind) {
                            c.running = false;
                            c.state = "Error".to_string();
                            c.detail = e;
                        }
                    }
                })
            }
            ComponentKind::Tftp => {
                let metrics = Arc::clone(&self.tftp_metrics);
                self.set_state(kind, true, "Running", &format!("root={}", cfg.tftp_root))
                    .await;
                tokio::spawn(async move {
                    if let Err(e) = tftp::run_tftp_server(cfg, metrics, rx, echo).await {
                        logger::error(&format!("TFTP server error: {}", e), echo);
                        let mut st = status.write().await;
                        if let Some(c) = st.components.iter_mut().find(|x| x.kind == kind) {
                            c.running = false;
                            c.state = "Error".to_string();
                            c.detail = e;
                        }
                    }
                })
            }
            ComponentKind::Http => {
                let metrics = Arc::clone(&self.http_metrics);
                let registry = Arc::clone(&self.registry);
                let agent_token = self.agent_token.clone();
                self.set_state(
                    kind,
                    true,
                    "Running",
                    &format!("url=http://{}:{}", server_ip, cfg.http_port),
                )
                .await;
                tokio::spawn(async move {
                    if let Err(e) = http::run_http_server(
                        cfg,
                        server_ip,
                        metrics,
                        registry,
                        agent_token,
                        rx,
                        echo,
                    )
                    .await
                    {
                        logger::error(&format!("HTTP server error: {}", e), echo);
                        let mut st = status.write().await;
                        if let Some(c) = st.components.iter_mut().find(|x| x.kind == kind) {
                            c.running = false;
                            c.state = "Error".to_string();
                            c.detail = e;
                        }
                    }
                })
            }
            ComponentKind::Iscsi => {
                let metrics = Arc::clone(&self.iscsi_metrics);
                let wb_metrics = Arc::clone(&self.wb_metrics);
                self.set_state(
                    kind,
                    true,
                    "Running",
                    &format!("IQN={}:target-main", cfg.iscsi_iqn_base),
                )
                .await;
                tokio::spawn(async move {
                    if let Err(e) =
                        iscsi::run_iscsi_server(cfg, server_ip, metrics, wb_metrics, rx, echo).await
                    {
                        logger::error(&format!("iSCSI target error: {}", e), echo);
                        let mut st = status.write().await;
                        if let Some(c) = st.components.iter_mut().find(|x| x.kind == kind) {
                            c.running = false;
                            c.state = "Error".to_string();
                            c.detail = e;
                        }
                    }
                })
            }
        };

        map.insert(kind, RunningHandle { shutdown_tx: tx, task });
        Ok(format!("{} dimulai", kind.display_name()))
    }

    pub async fn stop_component(&self, kind: ComponentKind) -> Result<String, String> {
        let handle = {
            let mut map = self.handles.lock().await;
            map.remove(&kind)
        };
        if let Some(h) = handle {
            let _ = h.shutdown_tx.send(true);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), h.task).await;
        }
        self.set_state(kind, false, "Stopped", "Dihentikan oleh admin (service utama tetap aktif)")
            .await;
        Ok(format!("{} dihentikan", kind.display_name()))
    }

    pub async fn control(&self, kind: ComponentKind, action: ComponentAction) -> Result<String, String> {
        logger::info(
            &format!("Kontrol komponen {:?} -> {:?}", kind, action),
            self.echo_stdout,
        );
        match action {
            ComponentAction::Start => self.start_component(kind).await,
            ComponentAction::Stop => self.stop_component(kind).await,
            ComponentAction::Restart => {
                let _ = self.stop_component(kind).await;
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                self.start_component(kind).await
            }
        }
    }

    pub async fn stop_all(&self) {
        for kind in [
            ComponentKind::Dhcp,
            ComponentKind::Tftp,
            ComponentKind::Http,
            ComponentKind::Iscsi,
        ] {
            let _ = self.stop_component(kind).await;
        }
    }
}
