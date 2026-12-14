use crate::{
    http::{api, endpoint, ensure_success, send},
    Untarrer,
};
use argh::FromArgs;
use color_eyre::{eyre::WrapErr, Report};
use std::{path::PathBuf, str::FromStr};

#[derive(FromArgs, Debug)]
/// ls or download templates
#[argh(subcommand, name = "template")]
pub struct Template {
    #[argh(subcommand)]
    /// what to do
    cmd: TemplateCommand,
}

impl Template {
    pub async fn run(&self, args: &super::Args) -> Result<(), Report> {
        match &self.cmd {
            TemplateCommand::Ls(x) => x.run(args).await,
            TemplateCommand::Download(x) => x.run(args).await,
        }
    }
}

#[derive(FromArgs, Debug)]
#[argh(subcommand)]
/// Template commands
pub enum TemplateCommand {
    Ls(Ls),
    Download(Download),
}

#[derive(FromArgs, Debug)]
#[argh(subcommand, name = "ls")]
/// List all templates
pub struct Ls {}

impl Ls {
    pub async fn run(&self, args: &super::Args) -> Result<(), Report> {
        let url = endpoint(&args.host, "/templates")?;

        #[derive(serde::Deserialize, Debug)]
        struct TemplateResponse {
            templates: Vec<String>,
        }

        let response: TemplateResponse = api(reqwest::Client::new().get(url))
            .await
            .wrap_err("failed to list templates")?;

        for templ in response.templates {
            println!("- {}", templ)
        }
        Ok(())
    }
}

#[derive(FromArgs, Debug)]
#[argh(subcommand, name = "download")]
/// Download template
pub struct Download {
    #[argh(positional)]
    /// the template to download
    name: String,

    #[argh(option, default = r#"PathBuf::from_str(".").unwrap()"#)]
    /// directory to place the exploit in
    path: PathBuf,
}

impl Download {
    pub async fn run(&self, args: &super::Args) -> Result<(), Report> {
        let url = endpoint(&args.host, &format!("/templates/{}", self.name))?;
        let response = ensure_success(send(reqwest::Client::new().get(url)).await?)
            .await
            .wrap_err_with(|| format!("failed to download template '{}'", self.name))?;
        let tar = response.bytes().await.wrap_err("failed to read download")?;

        let path = self.path.join(format!("templ_{}", self.name));

        Untarrer { data: tar.into() }
            .untar(&path)
            .wrap_err("failed to extract template")
    }
}
