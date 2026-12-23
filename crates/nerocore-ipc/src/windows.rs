use crate::{Request, Response, read_response, send_request};
use nerocore_platform::windows::pipe::{self, Listener};
pub use pipe::Stream;
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};
pub struct Endpoint(Listener);
impl Endpoint {
    pub fn bind(_: &Path) -> io::Result<Self> {
        Listener::bind("daemon").map(Self)
    }
    pub fn accept(&self) -> io::Result<Stream> {
        self.0.accept()
    }
}
/// The longest wait for each read and each write.
pub fn set_timeout(s: &mut Stream, timeout: Duration) -> io::Result<()> {
    s.set_timeout(timeout);
    Ok(())
}
pub fn path(_: &Path) -> PathBuf {
    pipe::name("daemon")
        .unwrap_or_else(|_| "unavailable".into())
        .into()
}
/// A connection to the endpoint of this user, without a request.
pub(crate) fn open(_: &Path) -> io::Result<Stream> {
    Ok(pipe::connect("daemon")?.0)
}
pub fn connect(dir: &Path, request: Request) -> io::Result<Stream> {
    let mut stream = open(dir)?;
    if request == Request::Subscribe {
        stream.set_timeout(Duration::from_secs(65));
    }
    send_request(&mut stream, request)?;
    Ok(stream)
}
pub fn query(dir: &Path, request: Request) -> io::Result<Response> {
    match read_response(connect(dir, request)?)? {
        Response::Error(s) => Err(io::Error::other(s)),
        r => Ok(r),
    }
}
pub fn running(_: &Path) -> io::Result<bool> {
    // An occupied name (including a busy or inaccessible instance) is not
    // evidence of shutdown. Require the pipe to actually disappear.
    match pipe::connect("daemon") {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(_) => Ok(true),
    }
}
