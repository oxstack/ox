//! Desktop controls for remote access by the host's key.
use ox_host_web::access;
pub use ox_host_web::access::Operation;

pub struct Report {
    pub access: access::Report,
}
impl From<access::Report> for Report {
    fn from(access: access::Report) -> Self {
        Self { access }
    }
}
pub fn run(op: Operation) -> Result<Report, String> {
    let paths = ox_host_service::Paths::discover().map_err(|e| e.to_string())?;
    access::run(&paths, op).map(Report::from)
}
