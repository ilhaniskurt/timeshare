/// The process listening on a port, as far as it can be seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListenerInfo {
    pub pid: Option<u32>,
    pub cmd: Option<String>,
}

/// Checks local TCP ports.
pub trait PortProbe: Send + Sync {
    fn bindable(&self, port: u16) -> bool;
    fn listener(&self, port: u16) -> Option<ListenerInfo>;
}
