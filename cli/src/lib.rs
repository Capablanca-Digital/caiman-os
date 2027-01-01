//! The Caimanos command line.
//!
//! A client of the API and nothing else: what Havana can do, this can do,
//! and a program that drives a cluster from outside can do it through
//! here. Every command takes `-o json` and ends with an exit code that
//! says what kind of trouble there was (see [`fail`]).

pub mod client;
pub mod fail;
pub mod output;
pub mod settings;

mod commands;

use clap::{Args, Parser, Subcommand};

use fail::{Done, Fail};
use output::{Format, Out};

#[derive(Parser)]
#[command(name = "caimanos", version, about = "Manage Caimanos from the command line", long_about = None, propagate_version = true, max_term_width = 100)]
pub struct Cli {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Args, Clone)]
#[command(next_help_heading = "With any command")]
pub struct Common {
    /// The API to talk to. Without it: the profile's, else this very node.
    #[arg(long, global = true, env = "CAIMANOS_API", value_name = "URL")]
    pub api: Option<String>,
    /// A token to use instead of the one saved by `auth login`.
    #[arg(long, global = true, env = "CAIMANOS_TOKEN", hide_env_values = true, value_name = "TOKEN")]
    pub token: Option<String>,
    /// The saved profile to use (see `config`).
    #[arg(long, global = true, env = "CAIMANOS_PROFILE", value_name = "NAME")]
    pub profile: Option<String>,
    /// A linked cluster to ask instead, through the one this talks to:
    /// by name or identifier (see `link list`). What you may do there is
    /// the lesser of your role here and what that cluster grants.
    #[arg(long = "cluster", global = true, env = "CAIMANOS_CLUSTER", value_name = "NAME")]
    pub at_cluster: Option<String>,
    /// A tenant to ask within, for an account of the provider: what is
    /// listed is the tenant's and what is made is made for it (see
    /// `tenant list`). An account of a tenant is within its own always.
    #[arg(long, global = true, env = "CAIMANOS_TENANT", value_name = "NAME")]
    pub tenant: Option<String>,
    /// How to show the answer.
    #[arg(short, long, global = true, value_enum, default_value = "table", value_name = "FORMAT")]
    pub output: Format,
    /// Show only these columns (with -o value, the values to print).
    #[arg(short = 'c', long = "column", global = true, value_delimiter = ',', value_name = "NAME")]
    pub columns: Vec<String>,
    /// Do what is asked without asking back.
    #[arg(short, long, global = true)]
    pub yes: bool,
    /// Say nothing that is not the answer.
    #[arg(short, long, global = true)]
    pub quiet: bool,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// Virtual machines.
    #[command(subcommand)]
    Vm(commands::vm::Vm),
    /// Volumes: disks apart from any one machine, attached to one or to none.
    #[command(subcommand)]
    Volume(commands::volume::Volume),
    /// Stores: where the disks that any node may run are kept.
    #[command(subcommand)]
    Store(commands::store::Store),
    /// The SAN: what the nodes see by iSCSI and Fibre Channel, and the
    /// iSCSI targets they log in to.
    #[command(subcommand)]
    San(commands::san::San),
    /// The nodes of the cluster.
    #[command(subcommand)]
    Node(commands::cluster::Node),
    /// The cluster: members, joining, its address, security, timing.
    #[command(subcommand)]
    Cluster(commands::cluster::Cluster),
    /// This cluster and the linked ones together: clusters, machines, nodes
    #[command(subcommand)]
    Everywhere(commands::everywhere::Everywhere),
    /// Links with other clusters: invite, link, see, undo
    #[command(subcommand)]
    Link(commands::link::Link),
    /// Networks machines can be connected to.
    #[command(subcommand)]
    Network(commands::network::Network),
    /// What may reach each machine: groups of machines and the rules between them.
    #[command(subcommand)]
    Firewall(commands::firewall::Firewall),
    /// Evening the nodes out: how full each is, and which moves would help.
    #[command(subcommand)]
    Drs(commands::drs::Drs),
    /// The images machines are made from.
    #[command(subcommand)]
    Image(commands::image::Image),
    /// Alerts: what is too much for too long right now, and the rules that say so.
    #[command(subcommand)]
    Alert(commands::alert::Alert),
    /// The graphics cards of the nodes.
    #[command(subcommand)]
    Gpu(commands::gpu::Gpu),
    /// Backups: a machine kept whole outside the stores it lives on, and made again from it.
    #[command(subcommand)]
    Backup(commands::backup::Backup),
    /// What has happened: the cluster's record of events.
    Events(commands::events::Events),
    /// Who asked for what, and how it ended: every change, every sign-in, every refusal.
    #[command(subcommand)]
    Audit(commands::audit::Audit),
    /// What the services of a node said: the API, the kernel, the monitor of a machine.
    Logs(commands::logs::Logs),
    /// Logging in, and your own password.
    #[command(subcommand)]
    Auth(commands::auth::Auth),
    /// Users and their roles: who may sign in, and what each may do.
    #[command(subcommand)]
    User(commands::user::User),
    /// Tenants: closed spaces with their own machines, volumes and users.
    #[command(subcommand)]
    Tenant(commands::tenant::Tenant),
    /// Saved profiles: which API, which token.
    #[command(subcommand)]
    Config(commands::auth::Config),
    /// Whether the API answers, and its version.
    Ping,
}

/// What a run needs: who to talk to and how to show it.
pub struct Run {
    pub api: client::Api,
    pub out: Out,
    pub yes: bool,
    pub profile: String,
    pub settings: settings::Settings,
}

impl Run {
    /// Before something that cannot be undone: the user types `word`, or
    /// has said `--yes`. A program with no terminal must say `--yes`.
    pub fn confirm(&mut self, what: &str, word: &str) -> Done {
        use std::io::{BufRead, IsTerminal, Write};
        if self.yes {
            return Ok(());
        }
        if !std::io::stdin().is_terminal() {
            return Err(Fail::usage(format!("{what} Say --yes to go ahead.")));
        }
        eprint!("{what}\nType {word} to go ahead: ");
        std::io::stderr().flush().ok();
        let mut typed = String::new();
        std::io::stdin().lock().read_line(&mut typed)?;
        if typed.trim() == word {
            Ok(())
        } else {
            Err(Fail::other("Nothing was done."))
        }
    }
}

/// Run a command line and give back what to print and the exit code.
pub async fn run(cli: Cli) -> (String, Done) {
    let settings = settings::Settings::load();
    let profile_name = settings.name_of(cli.common.profile.as_deref());
    let profile = settings.profile(&profile_name);
    // An empty variable is a variable not set.
    let asked_api = cli.common.api.clone().filter(|a| !a.trim().is_empty()).map(|a| a.trim_end_matches('/').to_string());
    let base = asked_api.clone().or(profile.api.clone()).unwrap_or_else(|| settings::LOCAL_API.into());
    // A saved token belongs to the API it was given by.
    let saved = if asked_api.is_none() || asked_api == profile.api { profile.token.clone() } else { None };
    let mut command = cli.command;
    let mut given = cli.common.token.clone().filter(|t| !t.is_empty());
    // In `cluster join` the --token of the line is the token of the join.
    // It was once sent as the session too, and the API turned the command
    // away as one that had not signed in.
    let mut no_join_token = false;
    if let Command::Cluster(commands::cluster::Cluster::Join { token, .. }) = &mut command {
        match given.take().filter(|t| commands::cluster::looks_like_a_join_token(t)) {
            Some(join) => *token = join,
            None => no_join_token = true,
        }
    }
    let token = given.or(saved);
    let mut run = Run {
        api: client::Api::new(&base, token),
        out: Out::new(cli.common.output, cli.common.columns.clone(), cli.common.quiet),
        yes: cli.common.yes,
        profile: profile_name,
        settings,
    };
    if no_join_token {
        let done = Err(Fail::new(fail::USAGE, "give the token of the join with --token: the line `caimanos cluster token` prints on a member of the cluster"));
        return (std::mem::take(&mut run.out.text), done);
    }
    if let Some(cluster) = cli.common.at_cluster.clone().filter(|c| !c.is_empty()) {
        run.api.at(cluster);
    }
    if let Some(tenant) = cli.common.tenant.clone().filter(|t| !t.is_empty()) {
        run.api.within(tenant);
    }
    let done = match command {
        Command::Vm(c) => commands::vm::run(&mut run, c).await,
        Command::Volume(c) => commands::volume::run(&mut run, c).await,
        Command::Store(c) => commands::store::run(&mut run, c).await,
        Command::San(c) => commands::san::run(&mut run, c).await,
        Command::Node(c) => commands::cluster::node(&mut run, c).await,
        Command::Cluster(c) => commands::cluster::run(&mut run, c).await,
        Command::Everywhere(e) => commands::everywhere::run(&mut run, e).await,
        Command::Link(l) => commands::link::run(&mut run, l).await,
        Command::Network(c) => commands::network::run(&mut run, c).await,
        Command::Firewall(c) => commands::firewall::run(&mut run, c).await,
        Command::Image(c) => commands::image::run(&mut run, c).await,
        Command::Drs(c) => commands::drs::run(&mut run, c).await,
        Command::Alert(c) => commands::alert::run(&mut run, c).await,
        Command::Gpu(c) => commands::gpu::run(&mut run, c).await,
        Command::Audit(c) => commands::audit::run(&mut run, c).await,
        Command::Logs(c) => commands::logs::run(&mut run, c).await,
        Command::Backup(c) => commands::backup::run(&mut run, c).await,
        Command::Events(c) => commands::events::run(&mut run, c).await,
        Command::Auth(c) => commands::auth::run(&mut run, c).await,
        Command::User(c) => commands::user::run(&mut run, c).await,
        Command::Tenant(c) => commands::tenant::run(&mut run, c).await,
        Command::Config(c) => commands::auth::config(&mut run, c).await,
        Command::Ping => commands::cluster::ping(&mut run).await,
    };
    (std::mem::take(&mut run.out.text), done)
}

/// The whole program: parse, run, print, and the exit code.
pub fn main_with(args: impl IntoIterator<Item = std::ffi::OsString>) -> i32 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() { fail::USAGE } else { 0 };
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime");
    let (text, done) = runtime.block_on(run(cli));
    print!("{text}");
    match done {
        Ok(()) => 0,
        Err(fail) => {
            eprintln!("caimanos: {}", fail.message);
            fail.code
        }
    }
}
