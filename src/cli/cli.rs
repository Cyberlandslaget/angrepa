use argh::{self, FromArgs};
use color_eyre::{eyre::eyre, Report};
use reqwest::Url;
use std::{io::Cursor, path::Path, process::exit};
use tar::Archive;
use tokio::time::Instant;

pub mod exploit;
pub mod template;

#[derive(FromArgs, Debug)]
/// cli
pub struct Args {
    #[argh(
        option,
        short = 'h',
        default = r#""http://angrepa.cybl:8000".parse().expect("invalid url")"#
    )]
    /// the ataka instance to connect to
    pub host: Url,

    #[argh(subcommand)]
    /// what to do
    cmd: Command,
}

#[derive(FromArgs, Debug)]
#[argh(subcommand)]
/// commands
enum Command {
    Ping(Ping),
    Exploit(exploit::Exploit),
    Template(template::Template),
}

#[derive(FromArgs, Debug)]
#[argh(subcommand, name = "ping")]
/// ping the server
struct Ping {}

#[tokio::main]
async fn main() {
    color_eyre::install().unwrap();

    let mut args = argh::from_env::<Args>();

    // add http:// if no prefix
    args.host = if args.host.cannot_be_a_base() {
        let inner = "http://".to_owned() + args.host.as_str();
        Url::try_from(inner.as_str()).expect("failed trying to fix url")
    } else {
        args.host
    };

    match &args.cmd {
        Command::Ping(ping) => ping.run(&args).await,
        Command::Exploit(expl) => expl.run(&args).await,
        Command::Template(templ) => templ.run(&args).await,
    }
}

impl Ping {
    async fn run(&self, args: &Args) {
        let client = reqwest::Client::new();

        let url = args.host.join("/ping").unwrap();

        let (resp, time) = {
            let before = Instant::now();
            let res = client.get(url.clone()).send().await;
            match res {
                Ok(res) => (res, before.elapsed()),
                Err(e) => {
                    if e.is_connect() {
                        println!("Cannot connect to '{}'!", url);
                    } else {
                        println!("Error: {:?}", e);
                    }
                    exit(1);
                }
            }
        };

        let text = resp.text().await.unwrap();
        println!("got {} in {:?}", text, time);
    }
}

fn tarify(path: &str) -> Result<Vec<u8>, Report> {
    use tar::Builder;

    let mut tar = Builder::new(Vec::new());

    tar.append_dir_all(".", path)?;
    tar.finish()?;

    Ok(tar.into_inner()?)
}

pub struct Untarrer {
    pub data: Vec<u8>,
}

impl Untarrer {
    /// Extracts the archive into `out_dir`
    ///
    /// Entries that would land outside `out_dir` (`..`, absolute paths) are
    /// rejected, since archives come from the server and may be malicious.
    pub fn untar(self, out_dir: &Path) -> Result<(), Report> {
        let mut tar = Archive::new(Cursor::new(self.data));
        std::fs::create_dir_all(out_dir)?;

        for file in tar.entries()? {
            let mut file = file?;
            let entry_path = file.path()?.into_owned();

            // unpack_in refuses to write outside out_dir, returning false
            if !file.unpack_in(out_dir)? {
                return Err(eyre!(
                    "refusing to extract '{}': it points outside '{}'",
                    entry_path.display(),
                    out_dir.display()
                ));
            }

            if file.header().entry_type().is_file() {
                println!("{}", out_dir.join(&entry_path).display());
            }
        }

        Ok(())
    }
}

#[derive(serde::Deserialize, Debug)]
struct GenericResponse {
    status: String,
    message: Option<String>,
}

impl GenericResponse {
    fn success(&self) -> bool {
        self.status == "ok"
    }
}

#[cfg(test)]
mod tests {
    use super::Untarrer;

    /// Builds a tar with one file, writing the raw name into the header so
    /// that malicious names are not normalized away by the builder
    fn tar_with_entry(name: &str, contents: &[u8]) -> Vec<u8> {
        let mut header = tar::Header::new_gnu();
        let name_field = &mut header.as_old_mut().name;
        name_field[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(contents.len() as u64);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_cksum();

        let mut builder = tar::Builder::new(Vec::new());
        builder.append(&header, contents).unwrap();
        builder.into_inner().unwrap()
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("angrepa_untar_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn extracts_nested_files() {
        let root = scratch_dir("ok");
        let out = root.join("out");

        let data = tar_with_entry("sub/exploit.py", b"print(1)");
        Untarrer { data }.untar(&out).unwrap();

        assert_eq!(
            std::fs::read(out.join("sub/exploit.py")).unwrap(),
            b"print(1)"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_parent_traversal() {
        let root = scratch_dir("slip");
        let out = root.join("out");

        let data = tar_with_entry("../evil.txt", b"pwned");
        assert!(Untarrer { data }.untar(&out).is_err());
        assert!(!root.join("evil.txt").exists());

        std::fs::remove_dir_all(root).unwrap();
    }
}
