//! Hands one file to a phone in the same network, for as long as [`Offer`] lives.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub use qrcodegen::QrCode;
use qrcodegen::QrCodeEcc;

use crate::apps::mime::{file_type, Globs};

/// How long a finished or cancelled offer may still take to go away.
const TICK: Duration = Duration::from_millis(100);
/// A phone opens a few connections ahead of time, and this is for one phone.
const AT_ONCE: usize = 8;
const PAGE: &str = include_str!("phone.html");
const DUCK: &str = include_str!("../../../assets/brand/quack-mark.svg");
/// The page is this one file and its picture: nothing in it runs or comes from elsewhere.
const PAGE_HEAD: &str = "Content-Type: text/html; charset=utf-8\r\nReferrer-Policy: no-referrer\r\n\
    Content-Security-Policy: default-src 'none'; img-src 'self'; style-src 'unsafe-inline'";

pub struct Offer {
    /// The address, for the camera of the phone.
    pub code: QrCode,
    over: Arc<AtomicBool>,
}

impl Offer {
    /// `picture` is asked for the PNG that the page shows, when the file may have one, and
    /// `sent` runs each time the phone got the whole file; both in other threads.
    pub fn start(
        path: &Path,
        picture: Option<impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static>,
        sent: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let here = lan_address().ok_or_else(|| {
            io::Error::other(tr!("This computer isn't on a local network.", "Este computador não está em uma rede local."))
        })?;
        let (address, over) = serve(path, here, picture, sent)?;
        let code = QrCode::encode_text(&address, QrCodeEcc::Medium).map_err(io::Error::other)?;
        Ok(Self { code, over })
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

struct Served<P, F> {
    /// Open from the start: what is sent is what was chosen, whatever happens to the name.
    file: File,
    len: u64,
    name: String,
    /// Only who read the code knows it.
    path: String,
    /// What the file is, for the phone.
    head: String,
    /// Where the file was, for its picture.
    chosen: PathBuf,
    /// Drawn once, when it is first asked for.
    drawn: OnceLock<Option<Vec<u8>>>,
    picture: Option<P>,
    over: Arc<AtomicBool>,
    sent: F,
}

fn serve(
    path: &Path,
    here: IpAddr,
    picture: Option<impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static>,
    sent: impl Fn() + Send + Sync + 'static,
) -> io::Result<(String, Arc<AtomicBool>)> {
    // Asked before opening, which would wait forever on a pipe.
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("not a regular file", "não é um arquivo regular")));
    }
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut secret = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut secret)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let encoded = crate::paths::percent_encode(&name);
    let kind = file_type(&Globs::load(), path).unwrap_or_else(|| "application/octet-stream".into());
    let listener = TcpListener::bind((here, 0))?;
    listener.set_nonblocking(true)?;
    let served = Arc::new(Served {
        path: format!("/{:032x}", u128::from_ne_bytes(secret)),
        head: format!(
            "Content-Type: {kind}\r\nContent-Disposition: attachment; filename*=UTF-8''{encoded}"
        ),
        over: Arc::default(),
        chosen: path.into(),
        drawn: OnceLock::new(),
        file,
        len,
        name,
        picture,
        sent,
    });
    let address = format!("http://{}{}", listener.local_addr()?, served.path);
    let over = served.over.clone();
    std::thread::Builder::new().name("qk-phone".into()).spawn(move || {
        while !served.over.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((phone, _)) if Arc::strong_count(&served) <= AT_ONCE => {
                    let served = served.clone();
                    let _ = std::thread::Builder::new().name("qk-phone".into()).spawn(move || {
                        if served.answer(phone).unwrap_or(false) {
                            (served.sent)();
                        }
                    });
                }
                _ => std::thread::sleep(TICK),
            }
        }
    })?;
    Ok((address, over))
}

/// Everything before the body of an answer.
fn head(about: &str, len: u64) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n{about}\r\nContent-Length: {len}\r\nX-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n"
    )
}

/// A name as the text of a page, never as part of it.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl<P: Fn() -> Option<Vec<u8>>, F> Served<P, F> {
    /// The PNG for the page; nothing for a file without one, nor when the name is now of
    /// another file, which nobody chose to show.
    fn drawn(&self) -> Option<&[u8]> {
        let draw = || {
            let png = self.picture.as_ref()?()?;
            let (sent, named) = (self.file.metadata().ok()?, std::fs::metadata(&self.chosen).ok()?);
            ((sent.dev(), sent.ino()) == (named.dev(), named.ino())).then_some(png)
        };
        self.drawn.get_or_init(draw).as_deref()
    }

    /// Sends all of `bytes`, however long the phone takes: it may stop reading until the person
    /// there agrees to the download. `false` when the offer ended first.
    fn give(&self, phone: &mut TcpStream, mut bytes: &[u8]) -> io::Result<bool> {
        while !bytes.is_empty() {
            if self.over.load(Ordering::Relaxed) {
                return Ok(false);
            }
            match phone.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => bytes = &bytes[written..],
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    fn page(&self) -> String {
        // Not drawn here: a slow one would hold the page, and the file is ready.
        let picture = match self.picture {
            Some(_) => format!("<img src=\"{}/picture\" alt=\"\">\n", self.path),
            None => String::new(),
        };
        // The name goes last: what it says is not filled in.
        PAGE.replace("{lang}", tr!("en", "pt-BR"))
            .replace("{duck}", &DUCK.trim().replace("0 0 512 512", "50 92 424 330"))
            .replace("{picture}", &picture)
            .replace("{size}", &crate::format_size(self.len))
            .replace("{path}", &self.path)
            .replace("{download}", tr!("Download", "Baixar"))
            .replace("{name}", &escaped(&self.name))
    }

    /// Whether the phone got the whole file.
    fn answer(&self, mut phone: TcpStream) -> io::Result<bool> {
        phone.set_nonblocking(false)?;
        phone.set_read_timeout(Some(Duration::from_secs(10)))?;
        phone.set_write_timeout(Some(Duration::from_secs(30)))?;
        let request = read_head(&mut phone)?;
        let mut words = request.split(' ');
        let (method, path) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        let part = path.strip_prefix(self.path.as_str()).filter(|_| matches!(method, "GET" | "HEAD"));
        let small = match part {
            Some("") => Some((PAGE_HEAD, self.page().into_bytes())),
            Some("/picture") => self.drawn().map(|png| ("Content-Type: image/png", png.to_vec())),
            _ => None,
        };
        if let Some((about, body)) = small {
            phone.write_all(head(about, body.len() as u64).as_bytes())?;
            if method == "GET" {
                phone.write_all(&body)?;
            }
            return Ok(false);
        }
        if part != Some("/file") {
            phone.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(false);
        }
        phone.write_all(head(&self.head, self.len).as_bytes())?;
        if method == "HEAD" {
            return Ok(false);
        }
        phone.set_write_timeout(Some(TICK))?;
        let mut chunk = vec![0; 128 * 1024];
        let mut at = 0;
        while at < self.len {
            let most = chunk.len().min((self.len - at).try_into().unwrap_or(usize::MAX));
            let read = self.file.read_at(&mut chunk[..most], at)?;
            if read == 0 || !self.give(&mut phone, &chunk[..read])? {
                return Ok(false);
            }
            at += read as u64;
        }
        phone.shutdown(std::net::Shutdown::Write)?;
        // Written is not received: the phone closes its side once it has everything, and only
        // after the person there agrees to the download.
        phone.set_read_timeout(Some(TICK))?;
        while !self.over.load(Ordering::Relaxed) {
            match phone.read(&mut chunk) {
                Ok(0) => return Ok(true),
                Ok(_) => {}
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }
}

/// The first line of a request, once all of its head has arrived.
fn read_head(phone: &mut TcpStream) -> io::Result<String> {
    let mut head = vec![];
    let mut chunk = [0; 2048];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = phone.read(&mut chunk)?;
        if read == 0 || head.len() > 16 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        head.extend_from_slice(&chunk[..read]);
    }
    Ok(String::from_utf8_lossy(&head).lines().next().unwrap_or_default().into())
}

/// The address of this computer in the network that leads out, where the phone should be too.
fn lan_address() -> Option<IpAddr> {
    let tunnel = |name: &str| {
        let flags = std::fs::read_to_string(format!("/sys/class/net/{name}/flags")).unwrap_or_default();
        let flags = u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).unwrap_or(0);
        flags & libc::IFF_POINTOPOINT as u32 != 0
    };
    let router = router(&std::fs::read_to_string("/proc/net/route").ok()?, tunnel)?;
    // Nothing is sent: the kernel only says which address it would send from.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((router, 9)).ok()?;
    socket.local_addr().ok().map(|here: SocketAddr| here.ip())
}

/// The preferred router in `/proc/net/route` that is not at the end of a tunnel: a phone is not
/// in the VPN of this computer, nor in the networks of its containers.
fn router(routes: &str, tunnel: impl Fn(&str) -> bool) -> Option<Ipv4Addr> {
    let ways = routes.lines().filter_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [name, "00000000", router, _, _, _, metric, "00000000", ..] = fields[..] else { return None };
        let router = u32::from_str_radix(router, 16).ok().filter(|&router| router != 0)?;
        (!tunnel(name)).then_some((metric.parse::<u32>().ok()?, router))
    });
    // As the bytes are in memory.
    ways.min().map(|(_, router)| router.to_ne_bytes().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn ask(address: &str, method: &str) -> TcpStream {
        let (host, path) = address.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let mut phone = TcpStream::connect(host).unwrap();
        // In two parts, as a network may deliver it.
        write!(phone, "{method} /{path} HTTP/1.1\r\nHost: {host}\r\n").unwrap();
        phone.flush().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        write!(phone, "Accept: */*\r\n\r\n").unwrap();
        phone
    }

    fn answer(address: &str, method: &str) -> (String, Vec<u8>) {
        let mut phone = ask(address, method);
        let mut all = vec![];
        phone.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|end| end == b"\r\n\r\n").unwrap() + 4;
        (String::from_utf8(all[..end].to_vec()).unwrap(), all[end..].to_vec())
    }

    #[test]
    fn a_phone_gets_the_whole_file_and_only_with_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f<b>érias 1.png");
        let content: Vec<u8> = (0..12_000_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &content).unwrap();
        let (tx, sent) = mpsc::channel();
        let (page, over) =
            serve(&path, Ipv4Addr::LOCALHOST.into(), Some(|| Some(b"png".to_vec())), move || tx.send(()).unwrap()).unwrap();
        let address = format!("{page}/file");
        assert_eq!(answer(&format!("{page}/picture"), "GET").1, b"png");
        // The name can change hands: what goes is what was chosen.
        std::fs::remove_file(&path).unwrap();

        let (head, body) = answer(&page, "GET");
        let body = String::from_utf8(body).unwrap();
        assert!(head.starts_with("HTTP/1.1 200 ") && head.contains("text/html") && head.contains("default-src 'none'"), "{head}");
        assert!(body.contains("<h1>f&lt;b&gt;érias 1.png</h1>") && !body.contains("<b>"), "{body}");
        let secret = &page[page.rfind('/').unwrap()..];
        assert!(body.contains(&format!("href=\"{secret}/file\"")) && body.contains(&format!("src=\"{secret}/picture\"")), "{body}");

        let (head, body) = answer(&address, "HEAD");
        assert!(head.starts_with("HTTP/1.1 200 ") && head.contains("Content-Length: 12000000\r\n"), "{head}");
        assert!(head.contains("filename*=UTF-8''f%3Cb%3E%C3%A9rias%201.png\r\n"), "{head}");
        assert!(body.is_empty());
        for wrong in [address[..address.len() - 1].to_string(), format!("{address}/.."), page.replace(secret, "/")] {
            let (head, body) = answer(&wrong, "GET");
            assert!(head.starts_with("HTTP/1.1 404 ") && !head.contains("rias") && body.is_empty(), "{head}");
        }
        assert!(answer(&address, "DELETE").0.starts_with("HTTP/1.1 404 "));
        // One that gives up in the middle does not count.
        let mut phone = ask(&address, "GET");
        phone.read_exact(&mut [0; 100]).unwrap();
        drop(phone);
        assert!(sent.recv_timeout(Duration::from_millis(400)).is_err());

        // The person takes a while to agree, with more to come than the network holds.
        let mut phone = ask(&address, "GET");
        std::thread::sleep(TICK * 5);
        let mut all = vec![];
        phone.read_to_end(&mut all).unwrap();
        drop(phone);
        assert!(all.ends_with(&content));
        sent.recv_timeout(Duration::from_secs(10)).unwrap();

        over.store(true, Ordering::Relaxed);
        assert!(sent.recv_timeout(Duration::from_secs(10)).is_err_and(|e| e == mpsc::RecvTimeoutError::Disconnected));
        let host = address.trim_start_matches("http://").split_once('/').unwrap().0;
        assert!(TcpStream::connect(host).is_err(), "nothing listens after the end");
    }

    #[test]
    fn the_picture_is_only_of_the_file_that_goes() {
        let dir = tempfile::tempdir().unwrap();
        let (path, other) = (dir.path().join("scan.png"), dir.path().join("other.png"));
        std::fs::write(&path, "chosen").unwrap();
        std::fs::write(&other, "private").unwrap();
        let now = path.clone();
        let picture = Some(move || std::fs::read(&now).ok());
        let (page, over) = serve(&path, Ipv4Addr::LOCALHOST.into(), picture, || {}).unwrap();
        std::fs::rename(other, &path).unwrap();
        assert!(answer(&format!("{page}/picture"), "GET").0.starts_with("HTTP/1.1 404 "));
        assert_eq!(answer(&format!("{page}/file"), "GET").1, b"chosen");
        over.store(true, Ordering::Relaxed);

        let (page, over) = serve(&path, Ipv4Addr::LOCALHOST.into(), None::<fn() -> _>, || {}).unwrap();
        assert!(!String::from_utf8(answer(&page, "GET").1).unwrap().contains("<img"), "a file without a picture");
        over.store(true, Ordering::Relaxed);
    }

    #[test]
    fn the_way_out_is_not_a_vpn_nor_a_container() {
        let routes = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            tun0\t00000000\t0100080A\t0003\t0\t0\t50\t00000000\t0\t0\t0\n\
            wg0\t00000000\t00000000\t0001\t0\t0\t40\t00000000\t0\t0\t0\n\
            wlp5s0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
            enp4s0\t00000000\t0112A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
            docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        let out = u32::from_str_radix("0112A8C0", 16).unwrap().to_ne_bytes();
        assert_eq!(router(routes, |name| name == "tun0"), Some(out.into()));
        assert_eq!(router("", |_| false), None);
    }
}
