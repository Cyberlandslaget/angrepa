use argh::{self, FromArgs};
use color_eyre::{eyre::eyre, Report};
use reqwest::Url;
use std::{
    io::{Cursor, Read},
    path::Path,
    process::exit,
};
use tar::Archive;
use tokio::time::Instant;

pub mod exploit;
pub mod http;
pub mod template;
use http::parse_host;

#[derive(FromArgs, Debug)]
/// cli
pub struct Args {
    #[argh(
        option,
        short = 'h',
        default = r#""http://angrepa.cybl:8000".parse().expect("invalid url")"#,
        from_str_fn(parse_host)
    )]
    /// the angrepa instance to connect to, e.g. 10.0.0.5:8000 (http:// is assumed)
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

    let args = argh::from_env::<Args>();

    let result = match &args.cmd {
        Command::Ping(ping) => ping.run(&args).await,
        Command::Exploit(expl) => expl.run(&args).await,
        Command::Template(templ) => templ.run(&args).await,
    };

    // a readable message and a non-zero exit code, so failures are scriptable
    if let Err(e) = result {
        eprintln!("{} {e:#}", colored::Colorize::red("error:"));
        exit(1);
    }
}

impl Ping {
    async fn run(&self, args: &Args) -> Result<(), Report> {
        let url = http::endpoint(&args.host, "/ping")?;

        let before = Instant::now();
        let response = http::send(reqwest::Client::new().get(url)).await?;
        let time = before.elapsed();

        let text = response.text().await?;
        println!("got {} in {:?}", text, time);
        Ok(())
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
    pub fn untar(self, out_dir: &Path) -> Result<(), Report> {
        let mut tar = Archive::new(Cursor::new(self.data));
        std::fs::create_dir_all(out_dir).unwrap();

        for file in tar.entries()? {
            let mut file = file?;

            let full_path = out_dir.join(file.header().path()?);

            if full_path
                .to_str()
                .ok_or(eyre!("failed to stringify path"))?
                .ends_with('/')
            {
                std::fs::create_dir_all(full_path)?
            } else {
                let mut data = Vec::new();
                file.read_to_end(&mut data)?;
                println!("{}", full_path.display());

                std::fs::write(full_path, data)?;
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
