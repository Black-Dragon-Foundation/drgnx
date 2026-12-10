pub struct Joins(Option<std::thread::JoinHandle<()>>);
impl Drop for Joins {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            drop(t.join());
        }
    }
}
pub struct Sends(tokio::sync::mpsc::Sender<u8>);
impl Drop for Sends {
    fn drop(&mut self) {
        let _sent = self.0.blocking_send(0);
    }
}
pub struct Reports;
impl Drop for Reports {
    fn drop(&mut self) {
        let _path = std::path::Path::new("a").join("b");
    }
}
