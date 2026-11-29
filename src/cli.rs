//! The command line.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "matara",
    version,
    about = "Work with a Matara from the terminal"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    #[command(flatten)]
    pub connection: Connection,

    /// json or text
    #[arg(
        short,
        long,
        value_name = "FORMAT",
        global = true,
        default_value = "json"
    )]
    pub output: Output,
}

/// Where Matara is and who is calling. Flags win over the environment.
#[derive(Debug, Args)]
pub struct Connection {
    /// Matara address, e.g. https://matara.example.com
    #[arg(
        long,
        value_name = "URL",
        env = "MATARA_URL",
        global = true,
        help_heading = "Connection"
    )]
    pub url: Option<String>,

    /// Access token (an API Token, mtr_…)
    #[arg(
        long,
        value_name = "TOKEN",
        env = "MATARA_TOKEN",
        hide_env_values = true,
        global = true,
        help_heading = "Connection"
    )]
    pub token: Option<String>,

    /// Read the token from a file
    #[arg(long, value_name = "PATH", global = true, help_heading = "Connection")]
    pub token_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Output {
    Json,
    Text,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Use a Matara whose address and token are saved, when no --url is given
    Use {
        /// Matara's address, as `matara docker up` or `matara` saved it
        #[arg(value_name = "URL")]
        url: String,
    },
    /// A complete Matara on this machine's Docker
    #[command(subcommand_required = true)]
    Docker {
        #[command(subcommand)]
        command: crate::stack::DockerCommand,
    },
    /// Work Orders
    #[command(name = "wo", visible_alias = "work-order", subcommand_required = true)]
    WorkOrder {
        #[command(subcommand)]
        command: WorkOrderCommand,
    },
    /// Floors: load a Revision from a folder, or save one as a folder
    #[command(subcommand_required = true)]
    Floor {
        #[command(subcommand)]
        command: FloorCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum FloorCommand {
    /// Load a folder as a new Revision of a Floor, creating the Floor when it does not exist
    #[command(after_help = LOAD_HELP)]
    Load(LoadArgs),
    /// Save a Revision of a Floor as a folder
    #[command(after_help = EXPORT_HELP)]
    Export(ExportArgs),
}

const LOAD_HELP: &str = "\
The folder holds `floor.yaml` (the Floor to load into, the Revision's settings, its Station Groups and Stations),
`stations/<name>/prompt.md` and `job.md`, and `skills/<name>/`. It is checked completely before anything is sent.
The Floor named in `floor.yaml` is created when Matara has none. Otherwise the Floor's default Revision (or
--from-revision) is forked and the folder is loaded into the fork; Work Orders already submitted stay on the
Revision they froze. The result is read back and compared with the folder. Prints the Floor's and the new
Revision's ids. The new Revision becomes the Floor's default only with --make-default, or when the Floor's default
Revision is still empty (a Floor this load created, or one an earlier load left unfinished).

Example:
  matara floor load floors/product-development --make-default";

const EXPORT_HELP: &str = "\
Writes `floor.yaml`, `stations/<name>/prompt.md` and `job.md`, and `skills/<name>/`, in the form `matara floor load`
reads. Values under `env` in a profile's harness settings may be secrets, and are written as they are in Matara;
check them before sharing the folder.

Example:
  matara floor export product-development --out floors/product-development";

#[derive(Debug, Args)]
pub struct LoadArgs {
    /// The folder holding floor.yaml
    #[arg(value_name = "DIR")]
    pub dir: PathBuf,

    /// Load into the Floor with this id, instead of the one `floor.yaml` names (needed when several share a name)
    #[arg(long, value_name = "ID")]
    pub floor: Option<String>,

    /// Fork this Revision (by id) instead of the Floor's default one
    #[arg(long, value_name = "REVISION")]
    pub from_revision: Option<String>,

    /// Make the new Revision the Floor's default
    #[arg(long)]
    pub make_default: bool,
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// The Floor's name or id
    #[arg(value_name = "FLOOR")]
    pub floor: String,

    /// The Revision to save, by id [default: the Floor's default Revision]
    #[arg(long, value_name = "REVISION")]
    pub revision: Option<String>,

    /// The folder to write; it must be new or empty
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum WorkOrderCommand {
    /// Create a Work Order on a Floor, with its input files
    #[command(after_help = CREATE_EXAMPLE)]
    Create(CreateArgs),
    /// Show a Work Order at a glance: plan, progress, spend, what waits on you, trouble
    #[command(after_help = SHOW_HELP)]
    Show(ShowArgs),
    /// List the Work Orders, newest first
    #[command(after_help = LIST_HELP)]
    List(ListArgs),
    /// Follow a Work Order and answer its open Questions
    #[command(after_help = RESUME_EXAMPLE)]
    Resume(ResumeArgs),
    /// Save what a Work Order returned, to judge it before accepting
    #[command(after_help = DOWNLOAD_EXAMPLE)]
    Download(DownloadArgs),
    /// Accept a Work Order returned for review; this ends it and cannot be undone
    #[command(after_help = ACCEPT_HELP)]
    Accept(AcceptArgs),
    /// Reject a Work Order returned for review, sending it back for another round
    #[command(after_help = REJECT_HELP)]
    Reject(RejectArgs),
    /// Answer a Work Order the Floor pushed back, and send it back to the Floor
    #[command(after_help = AMEND_HELP)]
    Amend(AmendArgs),
}

const SHOW_HELP: &str = "\
Reads Matara and tells, in plain words: the state and what to run next, the spend of the budget, the commitment
the Floor made, each item of the plan with its Station, state, time and spend (and what its agent last reported
while it works), what waits on you (open Questions, a delivery to review, a push back), trouble (held, crashed,
waiting for infrastructure, quiet agents) and the latest events. Text is the default; -o json gives the same as data.
--watch draws it again every few seconds, until the Work Order ends or needs you.

Example:
  matara wo show 01a21269-b270-7500-ba1d-ad5d1028ad8f --watch";

const LIST_HELP: &str = "\
One line per Work Order: its state, spend of budget, age, title and id. The newest 20 unless --all. Text is the
default; -o json gives the same as data.

Example:
  matara wo list --floor product-development";

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// The Work Order's id
    #[arg(value_name = "WORK_ORDER_ID")]
    pub work_order_id: String,

    /// Draw it again every few seconds, until the Work Order ends or needs you
    #[arg(short, long)]
    pub watch: bool,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only the Work Orders of this Floor (its name or id)
    #[arg(long, value_name = "FLOOR")]
    pub floor: Option<String>,

    /// Every Work Order, not only the newest 20
    #[arg(long)]
    pub all: bool,
}

const AMEND_HELP: &str = "\
For a Work Order the Floor pushed back: `matara wo resume` shows why. Shows the title, the push back and what you
send, then asks. The reply goes to the Floor as written, and the Work Order goes back to it for another look.
--title and --request-file also change the Work Order's title and request. Without a terminal --yes is required.
Nothing is sent if the Work Order moved while you were asked.

Example:
  matara wo amend 01a21269-b270-7500-ba1d-ad5d1028ad8f --reply-file answer.md";

const ACCEPT_HELP: &str = "\
Shows the title, the round and the spend, then asks. Accepting is final: the Work Order ends and cannot be sent
back. Without a terminal --yes is required. Nothing is sent if the Work Order moved while you were asked.

Example:
  matara wo accept 01a21269-b270-7500-ba1d-ad5d1028ad8f";

const REJECT_HELP: &str = "\
Shows the title, the round and the spend, then asks. The reason goes to the Floor as written, and the Work Order
goes back to work for another round. Without a terminal --yes is required.

Example:
  matara wo reject 01a21269-b270-7500-ba1d-ad5d1028ad8f --reason-file review.md";

const DOWNLOAD_EXAMPLE: &str = "\
Saves every File of the delivery, checking its sha256, and clones a git bundle next to it when git is on PATH
(no hooks run). Links are listed, not fetched. Prints the delivery's message, and the paths written on stdout.

Example:
  matara wo download 01a21269-b270-7500-ba1d-ad5d1028ad8f --out review/";

#[derive(Debug, Args)]
pub struct DownloadArgs {
    /// The Work Order's id
    #[arg(value_name = "WORK_ORDER_ID")]
    pub work_order_id: String,

    /// The folder to save into [default: ./<last 8 of the id>-round-<N>/]
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,

    /// The round to download [default: the latest]
    #[arg(long, value_name = "N")]
    pub round: Option<i64>,

    /// Save into a folder that is not empty
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct AcceptArgs {
    /// The Work Order's id
    #[arg(value_name = "WORK_ORDER_ID")]
    pub work_order_id: String,

    /// Do not ask before accepting (required without a terminal)
    #[arg(short, long)]
    pub yes: bool,

    /// The key a failed run printed, to retry it without acting twice
    #[arg(long, value_name = "KEY")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("why").required(true).args(["reason", "reason_file"]))]
pub struct RejectArgs {
    /// The Work Order's id
    #[arg(value_name = "WORK_ORDER_ID")]
    pub work_order_id: String,

    /// What to change, sent to the Floor as written
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,

    /// Read the reason from a file, sent as written
    #[arg(long, value_name = "FILE")]
    pub reason_file: Option<PathBuf>,

    /// Do not ask before rejecting (required without a terminal)
    #[arg(short, long)]
    pub yes: bool,

    /// The key a failed run printed, to retry it without acting twice
    #[arg(long, value_name = "KEY")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("answer").required(true).args(["reply", "reply_file"]))]
pub struct AmendArgs {
    /// The Work Order's id
    #[arg(value_name = "WORK_ORDER_ID")]
    pub work_order_id: String,

    /// Your answer to the Floor's reasons, sent as written
    #[arg(long, value_name = "TEXT")]
    pub reply: Option<String>,

    /// Read the reply from a file, sent as written
    #[arg(long, value_name = "FILE")]
    pub reply_file: Option<PathBuf>,

    /// A new title for the Work Order
    #[arg(long, value_name = "TITLE")]
    pub title: Option<String>,

    /// Read a new request from a file, replacing the Work Order's request as written
    #[arg(long, value_name = "FILE")]
    pub request_file: Option<PathBuf>,

    /// Do not ask before sending (required without a terminal)
    #[arg(short, long)]
    pub yes: bool,

    /// The key a failed run printed, to retry it without acting twice
    #[arg(long, value_name = "KEY")]
    pub idempotency_key: Option<String>,
}

const RESUME_EXAMPLE: &str = "\
Shows the Work Order's State, its spend and the open Questions to its customer, kept current, until it is
accepted or cancelled. Type a Question's number to answer it. Ctrl-C detaches and leaves the Work Order as it is.

Example:
  matara wo resume 01a21269-b270-7500-ba1d-ad5d1028ad8f";

#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// The Work Order's id
    #[arg(value_name = "WORK_ORDER_ID")]
    pub work_order_id: String,
}

const CREATE_EXAMPLE: &str = "\
Flags win over the front matter, and the front matter over MATARA_FLOOR and the defaults.

Example:
  export MATARA_URL=https://matara.example.com MATARA_TOKEN=mtr_...
  matara wo create work-orders/mem-lite/ --floor product-development --budget 12.50";

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// A Markdown file, or a folder holding work-order.md and inputs/
    #[arg(value_name = "WORK_ORDER")]
    pub work_order: PathBuf,

    /// Floor name or id, or `floor:` in the front matter
    #[arg(short, long, value_name = "FLOOR", env = "MATARA_FLOOR")]
    pub floor: Option<String>,

    /// Budget in dollars, e.g. 5 or 12.50, or `budget:` in the front matter
    #[arg(short, long, value_name = "USD")]
    pub budget: Option<String>,

    /// A file or folder to send as input; repeatable [default: the folder's inputs/]
    #[arg(short, long = "input", value_name = "PATH")]
    pub inputs: Vec<PathBuf>,

    /// Title, or `title:` in the front matter [default: the first heading]
    #[arg(short, long, value_name = "TITLE")]
    pub title: Option<String>,

    /// Customer User, by email or id, or `customer:` in the front matter [default: you]
    #[arg(long, value_name = "USER")]
    pub customer: Option<String>,

    /// Due date, or `due:` in the front matter
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub due: Option<String>,

    /// Run profile of the Floor's Root Station, or `profile:` [default: its recommended one]
    #[arg(long, value_name = "PROFILE")]
    pub profile: Option<String>,

    /// Show what would be sent, and stop
    #[arg(long)]
    pub dry_run: bool,

    /// Do not ask before creating
    #[arg(short, long)]
    pub yes: bool,

    /// Print the result and exit, instead of following the Work Order in the terminal
    #[arg(long)]
    pub detach: bool,

    /// The key a failed run printed, to retry it without creating the Work Order twice
    #[arg(long, value_name = "KEY")]
    pub idempotency_key: Option<String>,
}
