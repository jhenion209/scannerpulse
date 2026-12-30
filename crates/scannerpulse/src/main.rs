use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use scannerpulse::setup::change::Change;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{NaiveDate, SecondsFormat, Utc};
use scannerpulse::MIGRATOR;
use scannerpulse::accuracy::{self, Candidate, Run};
use scannerpulse::agent::Kind;
use scannerpulse::backfill::{self, Ask};
use scannerpulse::evaluation::{self, Draw};
use scannerpulse::localtime::TimeHow;
use scannerpulse::reader::{self, FileCall, ReadError};
use scannerpulse::roles::{Function, Role};
use scannerpulse::{accounts, favorites, ingest, jobs, lease, settings, streets, talkgroups, web};
use scannerpulse::{names, recorders};
use serde_json::json;
use sqlx::Row;
use sqlx::postgres::PgConnection;

/// How long a command waits for the database server to accept the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const USAGE: &str = "\
usage: scannerpulse db-update [--quiet]
       scannerpulse ingest
       scannerpulse lease
       scannerpulse web
       scannerpulse read --zone ZONE [--end-named] FILE...
       scannerpulse transcribe --talkgroup SYSTEM/NUMBER --from DAY --to DAY [--yes]
       scannerpulse asr sample --set NAME --talkgroups FILE --calls N --days N
                               [--min-seconds S] [--seed N] [--yes]
       scannerpulse asr todo --set NAME
       scannerpulse asr report --set NAME
       scannerpulse asr sets
       scannerpulse asr run --set NAME --server URL --model MODEL [--prompt-file FILE]
                            [--api openai|azure-openai|azure-speech] [--locale LOCALE]
       scannerpulse admin add NAME [--associate]
       scannerpulse admin password|disable|enable NAME
       scannerpulse admin role NAME super|associate
       scannerpulse admin allow|deny NAME FUNCTION...
       scannerpulse admin list
       scannerpulse admin password-signin on|off
       scannerpulse settings list
       scannerpulse settings set KEY JSON
       scannerpulse settings unset KEY
       scannerpulse favorites list
       scannerpulse favorites set NAME SYSTEM/NUMBER...
       scannerpulse favorites remove NAME
       scannerpulse streets
       scannerpulse streets import FILE...
       scannerpulse streets remove
       scannerpulse viewers
       scannerpulse rescan
       scannerpulse recorder list
       scannerpulse recorder add NAME FOLDER [--when-asked]
       scannerpulse recorder watch|ask|pause|bring-in|remove|start-names|end-names NAME
       scannerpulse recorder preview NAME
       scannerpulse names list
       scannerpulse names approve|dismiss SYSTEM/NUMBER NAME
       scannerpulse staging list
       scannerpulse staging new-system NAME
       scannerpulse staging map NAME SYSTEM
       scannerpulse staging discard NAME [--confirm NAME]
       scannerpulse storage list
       scannerpulse storage add NAME FOLDER
       scannerpulse storage remove NAME
       scannerpulse storage move FROM TO LOCATION [--confirm move]
       scannerpulse storage purge-before DAY [--confirm DAY]
       scannerpulse storage import NAME FOLDER [--review | --offset ±HH:MM] [--names start|end]
       scannerpulse storage consolidate NAME [--confirm move]
       scannerpulse talkgroups
       scannerpulse talkgroup transcribe SYSTEM/NUMBER on|off
       scannerpulse talkgroup streets SYSTEM/NUMBER on|off
       scannerpulse talkgroup rename SYSTEM/NUMBER NAME
       scannerpulse talkgroups uncorrected
       scannerpulse talkgroups identify [--confirm identify]
       scannerpulse calls retime RECORDER --names end [--confirm retime]
       scannerpulse calls retime RECORDER --undo [--confirm undo]
       scannerpulse talkgroup correct SYSTEM/NUMBER [--confirm NAME]
       scannerpulse talkgroup merge SYSTEM/NUMBER --into SYSTEM/NUMBER [--confirm NAME]
       scannerpulse talkgroup purge SYSTEM/NUMBER [--confirm NAME]
       scannerpulse queue retry-failed
       scannerpulse status
       scannerpulse audit [--since DAY] [--admin NAME] [--follow]
       scannerpulse report traffic
       scannerpulse ratings report [--since DAY]
       scannerpulse jobs list
       scannerpulse jobs show|stop ID
       scannerpulse jobs queue [--talkgroup SYSTEM/NUMBER] [--from DAY] [--to DAY] [--again] [--yes]
       scannerpulse jobs asr-run --set NAME --server URL --model MODEL [--prompt-file FILE]
                                 [--api openai|azure-openai|azure-speech] [--locale LOCALE]
       scannerpulse cert make --cert FILE --key FILE NAME...
       scannerpulse setup [--answers FILE] [--dry-run]
       scannerpulse backup
       scannerpulse tls install CERT KEY | tls self
       scannerpulse tls letsencrypt web|dns-cloudflare NAME...
       scannerpulse backups push pgbackrest|dump [off]
       scannerpulse backups location FOLDER
       scannerpulse disk push [off] | disk check
       scannerpulse second NAME [ADDRESS/PREFIX]
       scannerpulse uninstall [--remove-database] [--remove-backups] [--remove-archive]
       scannerpulse db promote | db rejoin | db switchover
       scannerpulse db move DB1 DB2 --hub ADDRESS [--referee REF [--referee-port PORT]]
       scannerpulse db move --switch | db move --retire | db move --cancel
       scannerpulse update [--check | --yes]
       scannerpulse agent | agent install
       scannerpulse archive move FOLDER [--switch]
       scannerpulse node serve | node status | node backup
       scannerpulse join info NAME... | join done NODE
       scannerpulse --version
       scannerpulse --help

db-update   create or update the database schema (reads DATABASE_URL)
ingest      watch the sources and file their calls into the archive, sharing
            the work with the other host through the lease, and transcribe
            them when transcription is on (reads DATABASE_URL,
            SCANNERPULSE_HOST, SCANNERPULSE_PREFERRED, and
            SCANNERPULSE_TRANSCRIPTION_API_KEY for servers that need a key)
lease       show which host holds the processing lease, and each host's
            heartbeat; exit 0 when the lease has a valid holder
web         serve the web interface and its API (reads DATABASE_URL,
            SCANNERPULSE_WEB_LISTEN, default 127.0.0.1:8080; HTTPS with
            SCANNERPULSE_TLS_CERT and SCANNERPULSE_TLS_KEY, which any address
            other machines reach needs;
            SCANNERPULSE_WEB_STATIC, the frontend's built files, and
            SCANNERPULSE_HOST, its name in the list of open pages, and
            SCANNERPULSE_OIDC_CLIENT_SECRET when admins sign in through an
            OIDC provider)
read        print what ingest reads from each file, one JSON line per file;
            ZONE is the time zone of the times in the file names
transcribe  queue the past calls of a talkgroup for transcription, from DAY to
            DAY (YYYY-MM-DD, local days, both included): the calls never tried
            and at least the minimum length; asks first unless --yes
asr         the transcription improvement module, when improvement_module.enabled
            is true:
  sample    draw an evaluation set from the talkgroups of FILE (one
            SYSTEM/NUMBER a line), as evenly as their calls allow across the
            talkgroups and the months of the last N days; a set that people
            have labeled is never replaced
  todo      list the set's calls that have no person's text yet
  report    score production's first output against the people's texts
  sets      list the evaluation sets, their labeled calls and kept runs
  run       transcribe the set's labeled calls with a candidate server, model
            and prompt, without saving any transcript, and keep the score
            (reads SCANNERPULSE_TRANSCRIPTION_API_KEY for servers that need a
            key)
admin       the admin accounts:
  add       add an account; asks for its password twice
  password  give an account a new password and end its sessions
  disable   disable an account and end its sessions (never the last one)
  enable    enable a disabled account
  list      list the accounts
  password-signin
            allow or refuse signing in with a password (on by default; the
            command line can always turn it back on)
settings    list, set or remove the administrator's settings; a value is JSON
            (text in double quotes, a number, true or false, or a list) and
            is checked as the parts that read it check it
favorites   list, set or remove the named favorite lists of talkgroups
streets     the street list that misheard street names are checked against: how
            much it holds; replace it with the address ranges of the FILEs
            (the .dbf of each county's ADDRFEAT file from the US Census
            Bureau); or remove it: the names then stay as heard
viewers     list the open pages of every web host
rescan      ask every running ingest to list its sources now
recorder    the SDRTrunk folders calls are taken from: list them; add one,
            watched (its files taken as they arrive) or --when-asked (its
            files wait until bring-in takes those it holds then); watch,
            ask, pause or remove one (its files stay in its folder, its calls
            in the archive); preview one (a sample of its files, each with
            what filing would do with it; nothing is changed). Every file
            taken, and every file that cannot be filed, is deleted from the
            folder
names       talkgroup names a recorder sent that differ from the stored
            ones: list them; approve one (the talkgroup is renamed, and its
            files wait for `talkgroup correct`) or dismiss one (that spelling
            is ignored from then on)
staging     system names that no system has, whose files wait in the
            archive's staging folder: list them; make one a new system; map
            one to an existing system for good (its files are filed under it
            and wait for `talkgroup correct`); or discard one (its staged
            files are deleted once its name is typed, or given by --confirm)
talkgroups  list the talkgroups and their transcription switches, and those
            that do without the street list;
            uncorrected: those whose files still carry an old name
talkgroup   turn a talkgroup's transcription on or off (its new calls only;
            `jobs queue --talkgroup` queues its past calls), or the checking
            of its street names against the street list (off for a talkgroup
            from outside the list's counties); rename a
            talkgroup (its files keep the old name until they are corrected;
            a recorder's other name for it is a proposal: see `names`);
            correct a talkgroup's files (folder, file name and title) after a
            rename, as a job, once its name is typed (or given by --confirm);
            merge a talkgroup into another of its system (its calls and
            favorites move, it goes, and the files are corrected), as a job,
            once the name of the talkgroup that goes is typed; purge a
            talkgroup (its calls are deleted and their files kept in the
            holding folder, setting purge.holding_path), as a job, once its
            name is typed
queue       retry-failed: put every failed call back in the queue
report      traffic: calls per 5 minutes over the last 120 days, as weekday and
            weekend profiles, and the quietest hours (for maintenance)
status      the admin page's Status tab, as JSON: the lease, ingest's files,
            the queue, the servers, the database, the checks after a failover
jobs        the long jobs, which the host holding the lease runs one at a time:
  list      the newest 50
  show      one job and its progress
  stop      stop a job (a running one stops after its current step)
  queue     queue past calls for transcription: those of one talkgroup, or
            without --talkgroup the backlog of every talkgroup whose
            transcription is on; from DAY and through DAY (local days) when
            given; asks first unless --yes
  asr-run   asr run as a job: the set's labeled calls, one a step
cert        make: write a certificate for the host names and addresses NAME
            (FILE, readable by all) and its private key (FILE, the owner's
            alone), good for five years; browsers warn once, since no
            authority signed it
setup       make this machine a ScannerPulse site, as root: asks Simple or
            Advanced, then the folders, the time zone, the first admin and
            transcription, shows what it will do, and does it after a yes
            (PostgreSQL 17, the scannerpulse account, the settings file, the
            certificate, the services); --answers FILE reads the answers
            instead (NAME=value lines, mode 600), --dry-run changes nothing.
            Run again on a site on one machine, it plans the site's
            conversion to high availability (the database machines, the
            referee, the second machine, the archive's share), which the
            admin page's Layout area then guides; CONVERT=yes in an answers
            file gives the plan instead
backup      take the nightly backups, as root (the backup timer runs it):
            pgBackRest (full on Sundays, differential otherwise) and a dump,
            the newest 14 kept, into SCANNERPULSE_BACKUPS; then each kind's
            time for the admin page, and its push address if one is set
tls         as root: install serves CERT and KEY (PEM, checked first) from
            now on; self goes back to a certificate this machine makes;
            letsencrypt has the site get Let's Encrypt's certificate for
            each NAME and renew it, proved over the web (port 443 from the
            internet) or through DNS at Cloudflare (asks for an API token,
            or reads it from standard input; never an argument)
backups     as root: push asks for an address (or reads it from standard
            input; never an argument, since it holds a token) to call after
            each backup of that kind that succeeds, and off removes it;
            location keeps the backups in FOLDER from
            now on, starting with a full backup there (the old ones stay)
disk        as root, on any of the install's machines: push asks for an
            address (or reads it from standard input; never an argument)
            and calls it every 5 minutes while / is less than 80% full, so
            that a monitor alerts when the calls stop; off stops it; check
            is one such call, which the timer runs
db          as root, with two database machines: promote, on the standby
            when the primary is gone, makes it the primary (refused while
            the other still answers as one); rejoin, on a former primary,
            makes it the new primary's standby; switchover, on the
            ScannerPulse machine, swaps the roles while both are healthy.
            With a referee, it promotes and rejoins by itself, and
            switchover asks it. move, on an install on one machine, moves
            its database to DB1 and DB2 (ADDRESS is this machine's address
            as they reach them): the plan, and this database opened to them;
            --switch makes DB1 the primary once it has caught up; --retire
            removes the old database once you agree; --cancel, before the
            switch, takes the site back to this machine's database alone
second      as root, on the first ScannerPulse machine with two database
            machines: adds NAME, a second ScannerPulse machine, which
            shares ADDRESS/PREFIX with this one; the database machines
            join again, then NAME joins
node        a database machine's, the referee's or the second ScannerPulse
            machine's own: serve is what the first ScannerPulse machine's key
            may run there (status, stop, start, promote [after LSN], follow
            HOST, switchover, version, update PROGRAM); backup, from its
            timer, dumps the database on the primary
join        on the ScannerPulse machine, as root, for a joining machine
            (a database machine, the referee or the second ScannerPulse
            machine): info gives its place and
            the plan; done notes it
update      as root, on the first ScannerPulse machine (or one machine
            alone): finds the newest release, checks its signature, brings
            the database's tables up to date, then updates the referee, the
            database machines, the second ScannerPulse machine and this one,
            one at a time, each answering before the next; --check only says
            what is newest and what each machine runs; --yes asks nothing
archive     as root, on an install without a second machine: move FOLDER
            compares the archive with FOLDER (a network share, usually, for
            a second machine) after the person copied it there, and says what
            is missing and the copy to run; with --switch it pauses filing,
            copies the calls filed since, compares again, points the install
            at FOLDER and files again (the old archive stays as it was)
agent       as root, the first ScannerPulse machine's root helper (its unit
            runs it): it carries out an update, a switchover or a step of the
            conversion to high availability an admin asks for on the admin
            page, and looks for a newer release once a day
            unless updates.check is false; install writes and starts its unit
            (setup does; an install from before 0.9.0 needs it once)
uninstall   undo setup, as root: the services, their units, the settings,
            the account and the program go; the archive, the database and
            the backups stay unless each is named, and each named one is
            deleted only after its name is typed";

/// The hub's side of a database machine joining.
#[derive(Debug, PartialEq, Eq)]
enum Joined {
    Info(Vec<String>),
    Done(String),
}

/// A database machine's own commands.
#[derive(Debug, PartialEq, Eq)]
enum NodeCommand {
    Serve,
    Status,
    Backup,
}

/// Changing the database machines' roles.
#[derive(Debug, PartialEq, Eq)]
enum DbCommand {
    Promote,
    Rejoin,
    Switchover,
}

/// Moving the database from this machine to two database machines.
#[derive(Debug, PartialEq, Eq)]
enum DbMove {
    Begin {
        nodes: [String; 2],
        hub: String,
        referee: Option<String>,
        /// The referee's port, when not 5432.
        referee_port: Option<u16>,
    },
    Switch,
    Retire,
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    DbUpdate {
        quiet: bool,
    },
    /// The disk heartbeat: `push` sets (or, `off`, stops) it; `check` is
    /// one heartbeat.
    DiskPush {
        off: bool,
    },
    DiskCheck,
    Ingest,
    Lease,
    Web,
    Read {
        zone: String,
        files: Vec<String>,
        /// The names give the call's end (SDRTrunk 0.6.1), not its start.
        end_named: bool,
    },
    Transcribe {
        talkgroup: String,
        from: String,
        to: String,
        yes: bool,
    },
    Asr(Asr),
    Admin(Admin),
    Settings(Settings),
    Favorites(Favorites),
    Streets(Streets),
    Viewers,
    Jobs(Jobs),
    Rescan,
    CertMake {
        cert: String,
        key: String,
        names: Vec<String>,
    },
    Setup {
        answers: Option<String>,
        dry_run: bool,
    },
    Backup,
    Change(scannerpulse::setup::change::Change),
    Uninstall(scannerpulse::setup::uninstall::Remove),
    Join(Joined),
    Node(NodeCommand),
    Db(DbCommand),
    DbMove(DbMove),
    /// `archive move NEW [--switch]`: the archive compared with NEW, or moved there.
    ArchiveMove {
        new: PathBuf,
        switch: bool,
    },
    /// `agent`: the root helper; `agent install` writes and starts its unit.
    Agent {
        install: bool,
    },
    /// `update`: `check` only reads the newest release; `yes` asks nothing.
    Update {
        check: bool,
        yes: bool,
    },
    Talkgroups,
    TalkgroupSwitch {
        switch: talkgroups::Switch,
        talkgroup: String,
        on: bool,
    },
    TalkgroupRename {
        talkgroup: String,
        name: String,
    },
    Uncorrected,
    Data(Data),
    Recorder(RecorderCommand),
    Storage(StorageCommand),
    Waiting(Waiting),
    RetryFailed,
    Status,
    /// `audit`: the audit log, oldest first; `follow` keeps printing new
    /// entries.
    Audit {
        since: Option<NaiveDate>,
        admin: Option<String>,
        follow: bool,
    },
    Traffic,
    /// `ratings report`: the stars given to transcripts, by model.
    Ratings {
        since: Option<NaiveDate>,
    },
    Version,
    Help,
}

/// The Data tab's jobs, which move files; each starts once the talkgroup's
/// name is typed or given with `--confirm`.
#[derive(Debug, PartialEq, Eq)]
enum Data {
    Correct {
        talkgroup: String,
        confirm: Option<String>,
    },
    Merge {
        talkgroup: String,
        into: String,
        confirm: Option<String>,
    },
    Purge {
        talkgroup: String,
        confirm: Option<String>,
    },
    /// Calls filed without a talkgroup get the one their file name names.
    Identify { confirm: Option<String> },
    /// Calls a recorder named with their end time move back by their length,
    /// or such a move is undone.
    Retime {
        recorder: String,
        /// Local days, first and last included, a run is kept to.
        days: Option<(chrono::NaiveDate, chrono::NaiveDate)>,
        names_end: bool,
        undo: bool,
        confirm: Option<String>,
    },
}

/// The street list that misheard street names are checked against.
#[derive(Debug, PartialEq, Eq)]
enum Streets {
    Show,
    Import(Vec<PathBuf>),
    Remove,
}

/// The recorders: the SDRTrunk folders ingest takes calls from.
#[derive(Debug, PartialEq, Eq)]
enum RecorderCommand {
    List,
    Add {
        name: String,
        folder: PathBuf,
        asked: bool,
    },
    Change {
        change: recorders::Change,
        name: String,
    },
    Preview {
        name: String,
    },
}

/// The storage locations, and moving a date range of calls into one.
#[derive(Debug, PartialEq, Eq)]
enum StorageCommand {
    List,
    Add {
        name: String,
        folder: PathBuf,
    },
    Remove {
        name: String,
    },
    Move {
        from: chrono::NaiveDate,
        until: chrono::NaiveDate,
        to: String,
        confirm: Option<String>,
    },
    PurgeBefore {
        before: chrono::NaiveDate,
        confirm: Option<String>,
    },
    /// Imports an older archive where it is; `review` reviews it only.
    Import {
        name: String,
        folder: PathBuf,
        review: bool,
        offset: Option<i32>,
        /// `--names end`: the file names give the calls' ends (SDRTrunk 0.6.1).
        name_time: Option<scannerpulse::reader::NameTime>,
    },
    Consolidate {
        name: String,
        confirm: Option<String>,
    },
}

/// What waits for the administrator: talkgroup name proposals and unknown
/// system names.
#[derive(Debug, PartialEq, Eq)]
enum Waiting {
    Names,
    Approve {
        talkgroup: String,
        name: String,
    },
    Dismiss {
        talkgroup: String,
        name: String,
    },
    Staging,
    NewSystem {
        system: String,
    },
    Map {
        system: String,
        to: String,
    },
    Discard {
        system: String,
        confirm: Option<String>,
    },
}

/// The improvement module's commands.
#[derive(Debug, PartialEq, Eq)]
enum Asr {
    Sample {
        set: String,
        talkgroups: String,
        calls: String,
        days: String,
        min_seconds: Option<String>,
        seed: Option<String>,
        yes: bool,
    },
    Todo {
        set: String,
    },
    Report {
        set: String,
    },
    Sets,
    Run {
        set: String,
        server: String,
        model: String,
        prompt_file: Option<String>,
        api: Option<String>,
        locale: Option<String>,
    },
}

/// The admin accounts' commands.
#[derive(Debug, PartialEq, Eq)]
enum Admin {
    /// A super admin, or with `--associate` an associate with every
    /// function off.
    Add(String, Role),
    Role(String, Role),
    /// Functions turned on (`true`) or off for an associate, by name.
    Switch(String, Vec<String>, bool),
    Password(String),
    Disable(String),
    Enable(String),
    List,
    PasswordSignin(bool),
}

/// The jobs' commands.
#[derive(Debug, PartialEq, Eq)]
enum Jobs {
    List,
    Show(i64),
    Stop(i64),
    Queue {
        talkgroup: Option<String>,
        from: Option<String>,
        to: Option<String>,
        again: bool,
        yes: bool,
    },
    AsrRun {
        set: String,
        server: String,
        model: String,
        prompt_file: Option<String>,
        api: Option<String>,
        locale: Option<String>,
    },
}

fn parse_jobs(args: &[&str]) -> Option<Jobs> {
    let text = |found: &HashMap<&str, &str>, flag: &str| found.get(flag).map(|v| v.to_string());
    match args {
        ["list"] => Some(Jobs::List),
        ["show", id] => id.parse().ok().map(Jobs::Show),
        ["stop", id] => id.parse().ok().map(Jobs::Stop),
        ["queue", rest @ ..] => {
            let found = flags(
                rest,
                &[],
                &["--talkgroup", "--from", "--to"],
                &["--again", "--yes"],
            )?;
            Some(Jobs::Queue {
                talkgroup: text(&found, "--talkgroup"),
                from: text(&found, "--from"),
                to: text(&found, "--to"),
                again: found.contains_key("--again"),
                yes: found.contains_key("--yes"),
            })
        }
        ["asr-run", rest @ ..] => {
            let found = flags(
                rest,
                &["--set", "--server", "--model"],
                &["--prompt-file", "--api", "--locale"],
                &[],
            )?;
            Some(Jobs::AsrRun {
                set: text(&found, "--set")?,
                server: text(&found, "--server")?,
                model: text(&found, "--model")?,
                prompt_file: text(&found, "--prompt-file"),
                api: text(&found, "--api"),
                locale: text(&found, "--locale"),
            })
        }
        _ => None,
    }
}

/// The favorite lists' commands.
#[derive(Debug, PartialEq, Eq)]
enum Favorites {
    List,
    Set(String, Vec<String>),
    Remove(String),
}

fn parse_favorites(args: &[&str]) -> Option<Favorites> {
    match args {
        ["list"] => Some(Favorites::List),
        ["set", name, talkgroups @ ..] if !talkgroups.is_empty() => Some(Favorites::Set(
            name.to_string(),
            talkgroups.iter().map(|t| t.to_string()).collect(),
        )),
        ["remove", name] => Some(Favorites::Remove(name.to_string())),
        _ => None,
    }
}

/// The settings' commands.
#[derive(Debug, PartialEq, Eq)]
enum Settings {
    List,
    Set(String, String),
    Unset(String),
}

fn parse_settings(args: &[&str]) -> Option<Settings> {
    match args {
        ["list"] => Some(Settings::List),
        ["set", key, value] => Some(Settings::Set(key.to_string(), value.to_string())),
        ["unset", key] => Some(Settings::Unset(key.to_string())),
        _ => None,
    }
}

fn parse_admin(args: &[&str]) -> Option<Admin> {
    match args {
        ["add", name] => Some(Admin::Add(name.to_string(), Role::Super)),
        ["add", name, "--associate"] => Some(Admin::Add(name.to_string(), Role::Associate)),
        ["role", name, role] => Some(Admin::Role(name.to_string(), Role::parse(role)?)),
        ["allow" | "deny", name, functions @ ..] if !functions.is_empty() => Some(Admin::Switch(
            name.to_string(),
            functions.iter().map(|f| f.to_string()).collect(),
            args[0] == "allow",
        )),
        ["password", name] => Some(Admin::Password(name.to_string())),
        ["disable", name] => Some(Admin::Disable(name.to_string())),
        ["enable", name] => Some(Admin::Enable(name.to_string())),
        ["list"] => Some(Admin::List),
        ["password-signin", "on"] => Some(Admin::PasswordSignin(true)),
        ["password-signin", "off"] => Some(Admin::PasswordSignin(false)),
        _ => None,
    }
}

/// `--flag value` pairs and lone switches, each given once, in any order.
/// `None` when a flag is unknown, repeated or without its value, or when a
/// `required` flag is missing.
fn flags<'a>(
    args: &[&'a str],
    required: &[&str],
    optional: &[&str],
    switches: &[&str],
) -> Option<HashMap<&'a str, &'a str>> {
    let mut found = HashMap::new();
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        let value = if switches.contains(flag) {
            rest = tail;
            ""
        } else if required.contains(flag) || optional.contains(flag) {
            let [value, tail @ ..] = tail else {
                return None;
            };
            if value.starts_with("--") {
                return None;
            }
            rest = tail;
            *value
        } else {
            return None;
        };
        if found.insert(*flag, value).is_some() {
            return None;
        }
    }
    required
        .iter()
        .all(|flag| found.contains_key(flag))
        .then_some(found)
}

fn parse_asr(args: &[&str]) -> Option<Asr> {
    let text = |found: &HashMap<&str, &str>, flag: &str| found.get(flag).map(|v| v.to_string());
    match args {
        ["sample", rest @ ..] => {
            let found = flags(
                rest,
                &["--set", "--talkgroups", "--calls", "--days"],
                &["--min-seconds", "--seed"],
                &["--yes"],
            )?;
            Some(Asr::Sample {
                set: text(&found, "--set")?,
                talkgroups: text(&found, "--talkgroups")?,
                calls: text(&found, "--calls")?,
                days: text(&found, "--days")?,
                min_seconds: text(&found, "--min-seconds"),
                seed: text(&found, "--seed"),
                yes: found.contains_key("--yes"),
            })
        }
        ["todo", rest @ ..] => Some(Asr::Todo {
            set: text(&flags(rest, &["--set"], &[], &[])?, "--set")?,
        }),
        ["sets"] => Some(Asr::Sets),
        ["report", rest @ ..] => Some(Asr::Report {
            set: text(&flags(rest, &["--set"], &[], &[])?, "--set")?,
        }),
        ["run", rest @ ..] => {
            let found = flags(
                rest,
                &["--set", "--server", "--model"],
                &["--prompt-file", "--api", "--locale"],
                &[],
            )?;
            Some(Asr::Run {
                set: text(&found, "--set")?,
                server: text(&found, "--server")?,
                model: text(&found, "--model")?,
                prompt_file: text(&found, "--prompt-file"),
                api: text(&found, "--api"),
                locale: text(&found, "--locale"),
            })
        }
        _ => None,
    }
}

/// What the command line asks for; `None` when it is not understood. The words
/// must match exactly: a mistyped flag must not run an update.
fn parse(args: &[&str]) -> Option<Command> {
    match args {
        ["db-update"] => Some(Command::DbUpdate { quiet: false }),
        ["db-update", "--quiet"] => Some(Command::DbUpdate { quiet: true }),
        ["ingest"] => Some(Command::Ingest),
        ["lease"] => Some(Command::Lease),
        ["web"] => Some(Command::Web),
        ["read", "--zone", zone, "--end-named", files @ ..] if !files.is_empty() => {
            Some(Command::Read {
                zone: zone.to_string(),
                files: files.iter().map(|file| file.to_string()).collect(),
                end_named: true,
            })
        }
        ["read", "--zone", zone, files @ ..] if !files.is_empty() && files[0] != "--end-named" => {
            Some(Command::Read {
                zone: zone.to_string(),
                files: files.iter().map(|file| file.to_string()).collect(),
                end_named: false,
            })
        }
        [
            "transcribe",
            "--talkgroup",
            talkgroup,
            "--from",
            from,
            "--to",
            to,
            rest @ ..,
        ] if matches!(rest, [] | ["--yes"]) => Some(Command::Transcribe {
            talkgroup: talkgroup.to_string(),
            from: from.to_string(),
            to: to.to_string(),
            yes: !rest.is_empty(),
        }),
        ["asr", rest @ ..] => parse_asr(rest).map(Command::Asr),
        ["admin", rest @ ..] => parse_admin(rest).map(Command::Admin),
        ["settings", rest @ ..] => parse_settings(rest).map(Command::Settings),
        ["favorites", rest @ ..] => parse_favorites(rest).map(Command::Favorites),
        ["streets"] => Some(Command::Streets(Streets::Show)),
        ["streets", "import", files @ ..] if !files.is_empty() => Some(Command::Streets(
            Streets::Import(files.iter().map(PathBuf::from).collect()),
        )),
        ["streets", "remove"] => Some(Command::Streets(Streets::Remove)),
        ["viewers"] => Some(Command::Viewers),
        ["jobs", rest @ ..] => parse_jobs(rest).map(Command::Jobs),
        ["rescan"] => Some(Command::Rescan),
        ["recorder", "list"] => Some(Command::Recorder(RecorderCommand::List)),
        ["recorder", "add", name, folder, rest @ ..] => {
            let found = flags(rest, &[], &[], &["--when-asked"])?;
            Some(Command::Recorder(RecorderCommand::Add {
                name: name.to_string(),
                folder: PathBuf::from(folder),
                asked: found.contains_key("--when-asked"),
            }))
        }
        ["recorder", "preview", name] => Some(Command::Recorder(RecorderCommand::Preview {
            name: name.to_string(),
        })),
        ["storage", "list"] => Some(Command::Storage(StorageCommand::List)),
        ["storage", "add", name, folder] => Some(Command::Storage(StorageCommand::Add {
            name: name.to_string(),
            folder: PathBuf::from(folder),
        })),
        ["storage", "remove", name] => Some(Command::Storage(StorageCommand::Remove {
            name: name.to_string(),
        })),
        ["storage", "move", from, until, to, rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Storage(StorageCommand::Move {
                from: from.parse().ok()?,
                until: until.parse().ok()?,
                to: to.to_string(),
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["storage", "purge-before", before, rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Storage(StorageCommand::PurgeBefore {
                before: before.parse().ok()?,
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["storage", "import", name, folder, rest @ ..] => {
            let found = flags(rest, &[], &["--offset", "--names"], &["--review"])?;
            let review = found.contains_key("--review");
            let offset = match found.get("--offset") {
                // The review counts the copies at every offset itself.
                Some(_) if review => return None,
                Some(text) => Some(scannerpulse::imports::parse_offset(text).ok()?),
                None => None,
            };
            let name_time = match found.get("--names") {
                Some(_) if review => return None,
                Some(text) => Some(text.parse().ok()?),
                None => None,
            };
            Some(Command::Storage(StorageCommand::Import {
                name: name.to_string(),
                folder: PathBuf::from(folder),
                review,
                offset,
                name_time,
            }))
        }
        ["storage", "consolidate", name, rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Storage(StorageCommand::Consolidate {
                name: name.to_string(),
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["names", "list"] => Some(Command::Waiting(Waiting::Names)),
        ["names", "approve", talkgroup, name] => Some(Command::Waiting(Waiting::Approve {
            talkgroup: talkgroup.to_string(),
            name: name.to_string(),
        })),
        ["names", "dismiss", talkgroup, name] => Some(Command::Waiting(Waiting::Dismiss {
            talkgroup: talkgroup.to_string(),
            name: name.to_string(),
        })),
        ["staging", "list"] => Some(Command::Waiting(Waiting::Staging)),
        ["staging", "new-system", system] => Some(Command::Waiting(Waiting::NewSystem {
            system: system.to_string(),
        })),
        ["staging", "map", system, to] => Some(Command::Waiting(Waiting::Map {
            system: system.to_string(),
            to: to.to_string(),
        })),
        ["staging", "discard", system, rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Waiting(Waiting::Discard {
                system: system.to_string(),
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["recorder", change, name] => Some(Command::Recorder(RecorderCommand::Change {
            change: change.parse().ok()?,
            name: name.to_string(),
        })),
        ["cert", "make", "--cert", cert, "--key", key, names @ ..] if !names.is_empty() => {
            Some(Command::CertMake {
                cert: cert.to_string(),
                key: key.to_string(),
                names: names.iter().map(|n| n.to_string()).collect(),
            })
        }
        ["setup", rest @ ..] => parse_setup(rest),
        ["backup"] => Some(Command::Backup),
        ["tls", "install", cert, key] => Some(Command::Change(Change::TlsInstall {
            cert: PathBuf::from(cert),
            key: PathBuf::from(key),
        })),
        ["tls", "self"] => Some(Command::Change(Change::TlsSelf)),
        [
            "tls",
            "letsencrypt",
            proof @ ("web" | "dns-cloudflare"),
            names @ ..,
        ] if !names.is_empty() => Some(Command::Change(Change::LetsEncrypt {
            dns: *proof == "dns-cloudflare",
            names: names.iter().map(|n| n.to_string()).collect(),
        })),
        ["backups", "push", kind] => Some(Command::Change(Change::Push {
            kind: kind.to_string(),
            off: false,
        })),
        ["backups", "push", kind, "off"] => Some(Command::Change(Change::Push {
            kind: kind.to_string(),
            off: true,
        })),
        ["disk", "push"] => Some(Command::DiskPush { off: false }),
        ["disk", "push", "off"] => Some(Command::DiskPush { off: true }),
        ["disk", "check"] => Some(Command::DiskCheck),
        ["second", name] => Some(Command::Change(Change::Second {
            name: name.to_ascii_lowercase(),
            shared: None,
        })),
        ["second", name, shared] => Some(Command::Change(Change::Second {
            name: name.to_ascii_lowercase(),
            shared: Some(shared.to_string()),
        })),
        ["backups", "location", folder] => {
            Some(Command::Change(Change::Location(PathBuf::from(folder))))
        }
        ["uninstall", rest @ ..] => parse_uninstall(rest),
        ["join", "info", names @ ..] if !names.is_empty() => Some(Command::Join(Joined::Info(
            names.iter().map(|n| n.to_string()).collect(),
        ))),
        ["join", "done", node] => Some(Command::Join(Joined::Done(node.to_string()))),
        ["node", "serve"] => Some(Command::Node(NodeCommand::Serve)),
        ["node", "status"] => Some(Command::Node(NodeCommand::Status)),
        ["node", "backup"] => Some(Command::Node(NodeCommand::Backup)),
        ["db", "promote"] => Some(Command::Db(DbCommand::Promote)),
        ["db", "rejoin"] => Some(Command::Db(DbCommand::Rejoin)),
        ["db", "switchover"] => Some(Command::Db(DbCommand::Switchover)),
        ["db", "move", "--switch"] => Some(Command::DbMove(DbMove::Switch)),
        ["db", "move", "--retire"] => Some(Command::DbMove(DbMove::Retire)),
        ["db", "move", "--cancel"] => Some(Command::DbMove(DbMove::Cancel)),
        ["db", "move", first, second, "--hub", hub] => Some(Command::DbMove(DbMove::Begin {
            nodes: [first.to_string(), second.to_string()],
            hub: hub.to_string(),
            referee: None,
            referee_port: None,
        })),
        [
            "db",
            "move",
            first,
            second,
            "--hub",
            hub,
            "--referee",
            referee,
        ] => Some(Command::DbMove(DbMove::Begin {
            nodes: [first.to_string(), second.to_string()],
            hub: hub.to_string(),
            referee: Some(referee.to_string()),
            referee_port: None,
        })),
        [
            "db",
            "move",
            first,
            second,
            "--hub",
            hub,
            "--referee",
            referee,
            "--referee-port",
            port,
        ] => Some(Command::DbMove(DbMove::Begin {
            nodes: [first.to_string(), second.to_string()],
            hub: hub.to_string(),
            referee: Some(referee.to_string()),
            referee_port: Some(port.parse().ok().filter(|p: &u16| *p > 0)?)
                .filter(|p| *p != scannerpulse::setup::steps::PORT_PG),
        })),
        ["archive", "move", new] => Some(Command::ArchiveMove {
            new: PathBuf::from(new),
            switch: false,
        }),
        ["archive", "move", new, "--switch"] => Some(Command::ArchiveMove {
            new: PathBuf::from(new),
            switch: true,
        }),
        ["agent"] => Some(Command::Agent { install: false }),
        ["agent", "install"] => Some(Command::Agent { install: true }),
        ["update"] => Some(Command::Update {
            check: false,
            yes: false,
        }),
        ["update", "--yes"] => Some(Command::Update {
            check: false,
            yes: true,
        }),
        ["update", "--check"] => Some(Command::Update {
            check: true,
            yes: false,
        }),
        ["talkgroups"] => Some(Command::Talkgroups),
        ["talkgroups", "uncorrected"] => Some(Command::Uncorrected),
        ["talkgroups", "identify", rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Data(Data::Identify {
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["calls", "retime", recorder, rest @ ..] => {
            let found = flags(
                rest,
                &[],
                &["--confirm", "--names", "--from", "--until"],
                &["--undo"],
            )?;
            let undo = found.contains_key("--undo");
            if undo && found.contains_key("--names") {
                return None;
            }
            let day = |flag| {
                found
                    .get(flag)
                    .map(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            };
            let days = match (day("--from"), day("--until")) {
                (None, None) => None,
                (Some(Some(from)), Some(Some(until))) if !undo => Some((from, until)),
                _ => return None,
            };
            let names_end = match found.get("--names") {
                None => false,
                Some(&"end") => true,
                Some(_) => return None,
            };
            Some(Command::Data(Data::Retime {
                recorder: recorder.to_string(),
                days,
                names_end,
                undo,
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["talkgroup", "correct", talkgroup, rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Data(Data::Correct {
                talkgroup: talkgroup.to_string(),
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["talkgroup", "merge", talkgroup, rest @ ..] => {
            let found = flags(rest, &["--into"], &["--confirm"], &[])?;
            Some(Command::Data(Data::Merge {
                talkgroup: talkgroup.to_string(),
                into: found["--into"].to_string(),
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["talkgroup", "purge", talkgroup, rest @ ..] => {
            let found = flags(rest, &[], &["--confirm"], &[])?;
            Some(Command::Data(Data::Purge {
                talkgroup: talkgroup.to_string(),
                confirm: found.get("--confirm").map(|c| c.to_string()),
            }))
        }
        ["talkgroup", "rename", talkgroup, name] => Some(Command::TalkgroupRename {
            talkgroup: talkgroup.to_string(),
            name: name.to_string(),
        }),
        [
            "talkgroup",
            switch @ ("transcribe" | "streets"),
            talkgroup,
            on @ ("on" | "off"),
        ] => Some(Command::TalkgroupSwitch {
            switch: match *switch {
                "streets" => talkgroups::Switch::Streets,
                _ => talkgroups::Switch::Transcribe,
            },
            talkgroup: talkgroup.to_string(),
            on: *on == "on",
        }),
        ["queue", "retry-failed"] => Some(Command::RetryFailed),
        ["status"] => Some(Command::Status),
        ["audit", rest @ ..] => {
            let found = flags(rest, &[], &["--since", "--admin"], &["--follow"])?;
            let since = match found.get("--since") {
                Some(day) => Some(day.parse::<NaiveDate>().ok()?),
                None => None,
            };
            Some(Command::Audit {
                since,
                admin: found.get("--admin").map(|name| name.to_string()),
                follow: found.contains_key("--follow"),
            })
        }
        ["ratings", "report", rest @ ..] => {
            let found = flags(rest, &[], &["--since"], &[])?;
            let since = match found.get("--since") {
                Some(day) => Some(day.parse::<NaiveDate>().ok()?),
                None => None,
            };
            Some(Command::Ratings { since })
        }
        ["report", "traffic"] => Some(Command::Traffic),
        ["--version"] => Some(Command::Version),
        ["--help"] => Some(Command::Help),
        _ => None,
    }
}

fn parse_uninstall(rest: &[&str]) -> Option<Command> {
    let mut remove = scannerpulse::setup::uninstall::Remove::default();
    for flag in rest {
        let part = match *flag {
            "--remove-database" => &mut remove.database,
            "--remove-backups" => &mut remove.backups,
            "--remove-archive" => &mut remove.archive,
            _ => return None,
        };
        if *part {
            return None;
        }
        *part = true;
    }
    Some(Command::Uninstall(remove))
}

fn parse_setup(mut rest: &[&str]) -> Option<Command> {
    let (mut answers, mut dry_run) = (None, false);
    loop {
        match rest {
            [] => return Some(Command::Setup { answers, dry_run }),
            ["--answers", file, more @ ..] if answers.is_none() => {
                answers = Some(file.to_string());
                rest = more;
            }
            ["--dry-run", more @ ..] if !dry_run => {
                dry_run = true;
                rest = more;
            }
            _ => return None,
        }
    }
}

fn main() -> ExitCode {
    // The machine's settings file, before any thread exists: a variable
    // already in the environment wins.
    let path = std::env::var_os("SCANNERPULSE_SETTINGS_FILE")
        .unwrap_or_else(|| scannerpulse::hostfile::DEFAULT_PATH.into());
    match scannerpulse::hostfile::to_apply(Path::new(&path), |name| {
        std::env::var_os(name).is_some()
    }) {
        Ok(pairs) => {
            for (name, value) in pairs {
                // SAFETY: no other thread exists yet, so none reads the
                // environment while it changes.
                unsafe { std::env::set_var(name, value) };
            }
        }
        Err(error) => {
            eprintln!("scannerpulse: {error}");
            return ExitCode::FAILURE;
        }
    }
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => run_to_end(runtime, run()),
        Err(error) => {
            eprintln!("scannerpulse: cannot start: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs a command to its end, then leaves without waiting for blocking
/// threads: a read on a hung share (a preview's) never ends, and dropping the
/// runtime would wait for it.
fn run_to_end(
    runtime: tokio::runtime::Runtime,
    command: impl Future<Output = ExitCode>,
) -> ExitCode {
    let code = runtime.block_on(command);
    runtime.shutdown_background();
    code
}

async fn run() -> ExitCode {
    // Lossy, so an argument that is not valid UTF-8 gets the usage text, not a panic.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let command = parse(&args);
    let has_database = std::env::var_os("DATABASE_URL").is_some();
    let audited = command
        .as_ref()
        .is_some_and(|command| records(command, has_database));
    let code = execute(command).await;
    if code == ExitCode::SUCCESS && (audited || WENT_AHEAD.load(Ordering::Relaxed)) {
        record_command(&args).await;
    }
    code
}

/// Set when a command that asks before it changes anything goes ahead:
/// `run` then records it.
static WENT_AHEAD: AtomicBool = AtomicBool::new(false);

/// Whether a command is recorded when it succeeds: it changes the site,
/// and is not the first setup, which made the site's database (there was
/// none to record in) and whose own commands recorded themselves.
fn records(command: &Command, has_database: bool) -> bool {
    // A database machine or the referee has no database to record in.
    changes_something(command)
        && (has_database
            || !matches!(
                command,
                Command::Setup { .. }
                    | Command::DiskPush { .. }
                    | Command::Change(Change::Push { .. })
            ))
}

/// Whether a command changes the site: when it succeeds, the audit log
/// records it. A command that only counts (without its `--yes` or
/// `--confirm`) changes nothing.
fn changes_something(command: &Command) -> bool {
    match command {
        Command::DbUpdate { .. }
        | Command::DiskPush { .. }
        | Command::Rescan
        | Command::Change(_)
        | Command::Db(_)
        | Command::DbMove(_)
        | Command::ArchiveMove { .. }
        | Command::TalkgroupSwitch { .. }
        | Command::TalkgroupRename { .. }
        | Command::RetryFailed
        | Command::Asr(Asr::Run { .. })
        | Command::Jobs(Jobs::Stop(_) | Jobs::AsrRun { .. })
        | Command::Recorder(RecorderCommand::Add { .. } | RecorderCommand::Change { .. })
        | Command::Storage(
            StorageCommand::Add { .. }
            | StorageCommand::Remove { .. }
            | StorageCommand::Import { .. },
        )
        | Command::Waiting(
            Waiting::Approve { .. }
            | Waiting::Dismiss { .. }
            | Waiting::NewSystem { .. }
            | Waiting::Map { .. },
        ) => true,
        Command::Setup { dry_run, .. } => !dry_run,
        Command::Update { check, .. } => !check,
        Command::Transcribe { yes, .. }
        | Command::Asr(Asr::Sample { yes, .. })
        | Command::Jobs(Jobs::Queue { yes, .. }) => *yes,
        Command::Admin(admin) => !matches!(admin, Admin::List),
        Command::Settings(settings) => !matches!(settings, Settings::List),
        Command::Favorites(favorites) => !matches!(favorites, Favorites::List),
        Command::Streets(streets) => !matches!(streets, Streets::Show),
        // Asked to type a name or a word (`--confirm` gives it): each
        // succeeds only once it was typed, and the change is made.
        Command::Data(
            Data::Correct { .. }
            | Data::Merge { .. }
            | Data::Purge { .. }
            | Data::Identify { .. }
            | Data::Retime { .. },
        )
        | Command::Storage(
            StorageCommand::Move { .. }
            | StorageCommand::PurgeBefore { .. }
            | StorageCommand::Consolidate { .. },
        )
        | Command::Waiting(Waiting::Discard { .. }) => true,
        _ => false,
    }
}

/// The audit log's entry of a command that changed something: the command
/// as typed. Its arguments hold no secret: passwords and tokens are read
/// from the terminal or standard input.
async fn record_command(args: &[&str]) {
    let what = format!("ran `scannerpulse {}`", as_typed(args));
    let mut conn = connect().await.map_err(|error| error.to_string());
    let recorded = scannerpulse::audit::record_command(
        Path::new(scannerpulse::audit::LOG_SOCKET),
        conn.as_mut().map_err(|why| why.clone()),
        &what,
    )
    .await;
    if let Err(error) = recorded {
        eprintln!("scannerpulse: the audit log did not record this command: {error}");
    }
}

/// Carries out a step of the conversion run on this machine: refused while
/// a job that changes archive files waits or runs, and the jobs of those
/// kinds refused while it runs (`steps`).
async fn as_step<T>(
    kind: Kind,
    step: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let options = match std::env::var("DATABASE_URL") {
        Ok(url) => scannerpulse::primary::options(&url).await.ok(),
        Err(_) => None,
    };
    scannerpulse::steps::carry_out(
        options.as_ref(),
        scannerpulse::steps::words(kind),
        &command_line_user(),
        |line| eprintln!("{line}"),
        step,
    )
    .await
}

/// The arguments as a shell would take them back: each with a character a
/// shell reads in single quotes.
fn as_typed(args: &[&str]) -> String {
    args.iter()
        .map(|arg| {
            let plain = !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+".contains(c));
            if plain {
                arg.to_string()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `scannerpulse audit`: the entries, oldest first, each time in the site's
/// zone; with `follow`, new entries as they come, read every 2 s.
async fn audit_log(since: Option<NaiveDate>, admin: Option<String>, follow: bool) -> CommandResult {
    use scannerpulse::audit;
    let mut conn = connect().await?;
    let zone = settings::load(&mut conn).await?.time_zone;
    let since = since.map(|day| audit::day_start(day, zone));
    let mut last = 0;
    loop {
        let entries = audit::list(&mut conn, last, since, admin.as_deref(), 1000).await?;
        for entry in &entries {
            println!("{}", audit::line(entry, zone));
            last = entry.id;
        }
        std::io::stdout().flush()?;
        if entries.len() == 1000 {
            continue;
        }
        if !follow {
            return Ok(ExitCode::SUCCESS);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn ratings_report(since: Option<NaiveDate>) -> CommandResult {
    let mut conn = connect().await?;
    // The site's zone matters only to say when a day starts.
    let since = match since {
        Some(day) => {
            let zone = settings::load(&mut conn).await?.time_zone;
            Some(scannerpulse::audit::day_start(day, zone))
        }
        None => None,
    };
    let rows = scannerpulse::ratings::report(&mut conn, since).await?;
    if rows.is_empty() {
        println!("no ratings");
        return Ok(ExitCode::SUCCESS);
    }
    println!("model  origin  ratings  calls  mean  1  2  3  4  5");
    for r in rows {
        println!(
            "{}  {}  {}  {}  {:.2}  {}  {}  {}  {}  {}",
            r.model.as_deref().unwrap_or("(none)"),
            r.origin,
            r.ratings,
            r.calls,
            r.mean,
            r.one,
            r.two,
            r.three,
            r.four,
            r.five
        );
    }
    Ok(ExitCode::SUCCESS)
}

async fn execute(command: Option<Command>) -> ExitCode {
    match command {
        Some(Command::DbUpdate { quiet }) => match db_update(quiet).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("db-update failed: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Ingest) => match ingest::Config::from_env() {
            Ok(config) => {
                let code = match ingest::run(config, shutdown()).await {
                    Ok(()) => 0,
                    Err(error) => {
                        scannerpulse::log::error(format!("ingest cannot run: {error}"));
                        1
                    }
                };
                // Exit now: dropping the runtime would wait for every blocking
                // thread, and a probe stuck on a hung mount never ends.
                std::process::exit(code)
            }
            Err(error) => {
                eprintln!("ingest: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Lease) => lease_status().await,
        Some(Command::Web) => match web::Config::from_env() {
            Ok(config) => match web::run(config, shutdown()).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    scannerpulse::log::error(format!("web cannot run: {error}"));
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("web: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Read {
            zone,
            files,
            end_named,
        }) => read(&zone, &files, end_named),
        Some(Command::Transcribe {
            talkgroup,
            from,
            to,
            yes,
        }) => match transcribe(&talkgroup, &from, &to, yes).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("transcribe: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Asr(command)) => match asr(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("asr: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Admin(command)) => match admin(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("admin: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Settings(command)) => match settings_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("settings: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Favorites(command)) => match favorites_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("favorites: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Streets(command)) => match streets_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("streets: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Jobs(command)) => match jobs_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("jobs: {error}");
                ExitCode::FAILURE
            }
        },
        Some(
            command @ (Command::Talkgroups
            | Command::TalkgroupSwitch { .. }
            | Command::TalkgroupRename { .. }
            | Command::Uncorrected
            | Command::RetryFailed),
        ) => match transcription_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Recorder(command)) => match recorder_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("recorder: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Storage(command)) => match storage_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("storage: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Waiting(command)) => match waiting_command(command).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Data(command)) => {
            let label = if matches!(command, Data::Retime { .. }) {
                "retime"
            } else {
                "talkgroup"
            };
            match data_command(command).await {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("{label}: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Traffic) => match traffic_command().await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("report: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Ratings { since }) => match ratings_report(since).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("ratings: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Audit {
            since,
            admin,
            follow,
        }) => match audit_log(since, admin, follow).await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("audit: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Status) => match status_command().await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("status: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::CertMake { cert, key, names }) => {
            match scannerpulse::cert::make(&names, Path::new(&cert), Path::new(&key)) {
                Ok(()) => {
                    println!("wrote the certificate {cert} and its key {key}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("cert make: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Setup { answers, dry_run }) => {
            match scannerpulse::setup::run(answers.as_deref().map(Path::new), dry_run).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("setup: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Backup) => {
            let (Ok(backups), Ok(url)) = (
                std::env::var("SCANNERPULSE_BACKUPS"),
                std::env::var("DATABASE_URL"),
            ) else {
                eprintln!(
                    "backup: SCANNERPULSE_BACKUPS and DATABASE_URL must be set; setup writes both in the settings file"
                );
                return ExitCode::FAILURE;
            };
            backups_taken(
                scannerpulse::backup::nightly(Path::new(&backups), &url, true),
                &url,
            )
            .await
        }
        Some(Command::Change(change)) => {
            let result = if matches!(change, Change::Second { .. }) {
                as_step(Kind::Second, async {
                    scannerpulse::setup::change::run_change(change)
                        .await
                        .map_err(|error| error.to_string())
                })
                .await
            } else {
                scannerpulse::setup::change::run_change(change)
                    .await
                    .map_err(|error| error.to_string())
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::DiskPush { off }) => match as_root() {
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
            Ok(()) => node_answer(
                scannerpulse::setup::disk::push(off, Path::new(scannerpulse::setup::BINARY)).await,
            ),
        },
        Some(Command::DiskCheck) => node_answer(
            scannerpulse::setup::disk::check(Path::new(scannerpulse::setup::disk::PUSH)).await,
        ),
        Some(Command::Join(joined)) => node_answer(join_command(joined)),
        Some(Command::Node(command)) => node_answer(match command {
            NodeCommand::Serve => as_root().and_then(|()| scannerpulse::setup::node::serve()),
            NodeCommand::Status => as_root().and_then(|()| {
                serde_json::to_string(&scannerpulse::setup::node::status())
                    .map_err(|e| e.to_string())
            }),
            NodeCommand::Backup => {
                return match scannerpulse::setup::node::backup() {
                    Ok(outcomes) if outcomes.is_empty() => {
                        println!("a standby: the primary takes the backups");
                        ExitCode::SUCCESS
                    }
                    Ok(outcomes) => {
                        backups_taken(outcomes, &scannerpulse::setup::node::local_url()).await
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        ExitCode::FAILURE
                    }
                };
            }
        }),
        Some(Command::Db(command)) => node_answer(as_root().and_then(|()| match command {
            DbCommand::Promote => scannerpulse::setup::node::db_promote(),
            DbCommand::Rejoin => scannerpulse::setup::node::db_rejoin(|question| {
                inquire::Confirm::new(question)
                    .with_default(false)
                    .prompt()
                    .unwrap_or(false)
            }),
            DbCommand::Switchover => {
                scannerpulse::setup::node::db_switchover(|line| println!("{line}"))
            }
        })),
        Some(Command::DbMove(command)) => {
            let result = match as_root() {
                Err(error) => Err(error),
                Ok(()) => match command {
                    DbMove::Begin {
                        nodes,
                        hub,
                        referee,
                        referee_port,
                    } => {
                        // Run again, the move reads its plan: the database
                        // may be restarting under pg_autoctl.
                        let mut conn = connect().await.ok();
                        as_step(
                            Kind::DbMove,
                            scannerpulse::setup::db_move::begin(
                                conn.as_mut(),
                                nodes,
                                hub,
                                referee,
                                referee_port,
                            ),
                        )
                        .await
                    }
                    // A terminal gone mid-switch must not panic it.
                    DbMove::Switch => {
                        as_step(
                            Kind::DbSwitch,
                            scannerpulse::setup::db_move::switch(|line| {
                                let _ = writeln!(std::io::stdout(), "{line}");
                            }),
                        )
                        .await
                    }
                    DbMove::Retire => {
                        as_step(
                            Kind::DbRetire,
                            scannerpulse::setup::db_move::retire(|question| {
                                inquire::Confirm::new(question)
                                    .with_default(false)
                                    .prompt()
                                    .unwrap_or(false)
                            }),
                        )
                        .await
                    }
                    DbMove::Cancel => {
                        scannerpulse::setup::db_move::cancel(|question| {
                            inquire::Confirm::new(question)
                                .with_default(false)
                                .prompt()
                                .unwrap_or(false)
                        })
                        .await
                    }
                },
            };
            node_answer(result.map_err(|error| format!("db move: {error}")))
        }
        Some(Command::ArchiveMove { new, switch }) => {
            let result = match as_root() {
                Ok(()) => match connect().await {
                    Ok(mut conn) => {
                        let kind = if switch {
                            Kind::ArchiveSwitch
                        } else {
                            Kind::ArchiveCheck
                        };
                        // A terminal gone mid-switch must not panic it.
                        as_step(kind, async {
                            scannerpulse::setup::archive_move::run(
                                &mut conn,
                                &new,
                                switch,
                                |line| {
                                    let _ = writeln!(std::io::stdout(), "{line}");
                                },
                            )
                            .await
                            .map(|(_, said)| said)
                        })
                        .await
                    }
                    Err(error) => Err(error.to_string()),
                },
                Err(error) => Err(error),
            };
            node_answer(result.map_err(|error| format!("archive move: {error}")))
        }
        Some(Command::Agent { install: true }) => {
            node_answer(as_root().and_then(|()| scannerpulse::agent::install()))
        }
        Some(Command::Agent { install: false }) => match as_root() {
            Ok(()) => match scannerpulse::agent::serve(shutdown()).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    scannerpulse::log::error(format!("agent cannot run: {error}"));
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("agent: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Update { check, yes }) => {
            let result = match as_root() {
                Ok(()) => {
                    scannerpulse::update::run(
                        check,
                        false,
                        |line| println!("{line}"),
                        |question| {
                            yes || inquire::Confirm::new(question)
                                .with_default(false)
                                .prompt()
                                .unwrap_or(false)
                        },
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            node_answer(result.map_err(|error| format!("update: {error}")))
        }
        Some(Command::Uninstall(remove)) => {
            match scannerpulse::setup::uninstall::run_uninstall(remove).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("uninstall: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Rescan) => match connect().await {
            Ok(mut conn) => match ingest::request_rescan(&mut conn).await {
                Ok(()) => {
                    println!("every running ingest lists its sources now");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("rescan: {error}");
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("rescan: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Viewers) => match viewers().await {
            Ok(code) => code,
            Err(error) => {
                eprintln!("viewers: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Version) => {
            println!("scannerpulse {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(Command::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Completes at Ctrl-C or SIGTERM, which systemd sends at a stop.
async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

/// Prints a node or join command's answer, or its error.
fn node_answer(result: Result<String, String>) -> ExitCode {
    match result {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn as_root() -> Result<(), String> {
    if rustix::process::geteuid().is_root() {
        Ok(())
    } else {
        Err("this changes the machine's own database: run it as root (sudo /usr/local/bin/scannerpulse ...)".into())
    }
}

/// The hub's side of a join, as root: the plan is root's alone.
fn join_command(joined: Joined) -> Result<String, String> {
    as_root()?;
    match joined {
        Joined::Info(names) => scannerpulse::setup::join::info(&names),
        Joined::Done(node) => {
            let mut keys = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut keys)
                .map_err(|error| format!("cannot read the host keys: {error}"))?;
            scannerpulse::setup::join::done(&node, &keys)
        }
    }
}

/// One connection to DATABASE_URL, not a pool: a refused connection fails at
/// once with the real error. An address that never answers would wait for the
/// operating system's own limit, which is minutes, so give up after
/// CONNECT_TIMEOUT.
async fn connect() -> Result<PgConnection, Box<dyn std::error::Error>> {
    let url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is not set")?;
    Ok(scannerpulse::primary::connect(&url, CONNECT_TIMEOUT).await?)
}

async fn lease_status() -> ExitCode {
    let status = match connect().await {
        Ok(mut conn) => lease::status(&mut conn).await.map_err(Into::into),
        Err(error) => Err(error),
    };
    match status {
        Ok(status) => {
            for line in status.lines() {
                println!("{line}");
            }
            if status.valid() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("lease: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn db_update(quiet: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut conn = connect().await?;
    let before = applied(&mut conn).await?;
    MIGRATOR.run(&mut conn).await?;
    if !quiet {
        let rows =
            sqlx::query("SELECT version, description FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&mut conn)
                .await?;
        for row in &rows {
            let version: i64 = row.get("version");
            let description: String = row.get("description");
            let state = if before.contains(&version) {
                "present"
            } else {
                "applied now"
            };
            println!("{version:04} {description}: {state}");
        }
        println!(
            "schema is up to date ({} applied now)",
            rows.len() - before.len()
        );
    }
    Ok(())
}

/// Queues the past calls of a talkgroup, with a count first and progress.
async fn transcribe(
    talkgroup: &str,
    from: &str,
    to: &str,
    yes: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let (system, number) =
        talkgroup_name(talkgroup).ok_or("write the talkgroup as SYSTEM/NUMBER")?;
    let day = |text: &str| {
        NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .map_err(|_| format!("{text} is not a day such as 2031-01-15"))
    };
    let ask = Ask {
        system: system.to_string(),
        number,
        from: day(from)?,
        to: day(to)?,
    };
    let mut conn = connect().await?;
    let zone = settings::load(&mut conn).await?.time_zone;
    let transcription = settings::load_transcription(&mut conn)
        .await?
        .ok_or("transcription is off: turn it on first")?;
    let min_ms = transcription.min_duration_ms;
    let plan = backfill::plan(&mut conn, &ask, zone, min_ms).await?;
    println!(
        "{} calls of {talkgroup} from {from} to {to} were never tried and are at least {min_ms} ms long",
        plan.count
    );
    if !plan.talkgroup_on {
        println!("note: transcription is off for this talkgroup, so its new calls are not queued");
    }
    if plan.count == 0 {
        return Ok(());
    }
    if !yes && !confirm(&format!("queue {} calls? [y/N] ", plan.count))? {
        println!("nothing was queued");
        return Ok(());
    }
    let started = Instant::now();
    let total = plan.count;
    let queued = backfill::run(&mut conn, &plan.past, 1000, |n| {
        let rate = n as f64 / started.elapsed().as_secs_f64().max(0.001);
        println!("queued {n} of {total} ({rate:.0} calls/s)");
    })
    .await?;
    println!(
        "done: {queued} calls queued in {:.1} s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// A talkgroup written SYSTEM/NUMBER.
fn talkgroup_name(text: &str) -> Option<(&str, i64)> {
    text.rsplit_once('/')
        .and_then(|(system, number)| Some((system, number.parse::<i64>().ok()?)))
        .filter(|(system, _)| !system.is_empty())
}

type CommandResult = Result<ExitCode, Box<dyn std::error::Error>>;

async fn admin(command: Admin) -> CommandResult {
    let mut conn = connect().await?;
    match command {
        Admin::Add(login, role) => {
            accounts::check_login(&login)?;
            let password = new_password()?;
            let hash = accounts::new_hash(&password)?;
            accounts::add_hashed(&mut conn, &login, &hash, role).await?;
            println!("added {login}, {}", role.name());
        }
        Admin::Role(login, role) => {
            accounts::set_role(&mut conn, &login, role).await?;
            println!("{login} is {}", role.name());
        }
        Admin::Switch(login, names, on) => {
            let mut functions = Vec::new();
            for name in &names {
                functions.push(Function::parse(name).ok_or_else(|| {
                    format!(
                        "there is no function {name}; the functions are: {}",
                        Function::ALL.map(Function::name).join(", ")
                    )
                })?);
            }
            accounts::switch(&mut conn, &login, &functions, on).await?;
            println!(
                "{} {} for {login}",
                names.join(", "),
                if on { "on" } else { "off" }
            );
        }
        Admin::Password(login) => {
            let password = new_password()?;
            accounts::set_password(&mut conn, &login, &password).await?;
            println!("{login} has a new password; its sessions have ended");
        }
        Admin::Disable(login) => {
            accounts::disable(&mut conn, &login).await?;
            println!("{login} is disabled; its sessions have ended");
        }
        Admin::Enable(login) => {
            accounts::enable(&mut conn, &login).await?;
            println!("{login} is enabled");
        }
        Admin::List => {
            for admin in accounts::list(&mut conn).await? {
                let how = match (admin.password, admin.oidc) {
                    (true, true) => "password and OIDC",
                    (true, false) => "password",
                    (false, true) => "OIDC",
                    (false, false) => "no way to sign in",
                };
                let last = admin
                    .last_sign_in
                    .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
                    .unwrap_or_else(|| "never".into());
                let may = if admin.role == "super" {
                    "every function".to_string()
                } else if admin.functions.is_empty() {
                    "no function".to_string()
                } else {
                    admin.functions.join(",")
                };
                println!(
                    "{}\t{}\t{}\t{may}\t{how}\tlast sign-in {last}",
                    admin.login,
                    admin.role,
                    if admin.disabled {
                        "disabled"
                    } else {
                        "enabled"
                    },
                );
            }
        }
        Admin::PasswordSignin(on) => {
            accounts::set_password_signin(&mut conn, on).await?;
            println!("password sign-in is {}", if on { "on" } else { "off" });
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn settings_command(command: Settings) -> CommandResult {
    let mut conn = connect().await?;
    match command {
        Settings::List => {
            let mut values: Vec<(String, serde_json::Value)> =
                settings::all(&mut conn).await?.into_iter().collect();
            values.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, value) in values {
                println!("{key}\t{value}");
            }
        }
        Settings::Set(key, text) => {
            let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
                format!("{text} is not JSON: write text in quotes, such as '\"UTC\"'")
            })?;
            settings::change(&mut conn, &key, Some(&value)).await?;
            println!("{key} is {value}");
        }
        Settings::Unset(key) => {
            settings::change(&mut conn, &key, None).await?;
            println!("{key} is removed");
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn favorites_command(command: Favorites) -> CommandResult {
    let mut conn = connect().await?;
    match command {
        Favorites::List => {
            let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
                "SELECT f.name, COALESCE(array_agg(s.name || '/' || t.number ORDER BY s.name, t.number) \
                        FILTER (WHERE t.id IS NOT NULL), '{}') \
                 FROM favorites f \
                 LEFT JOIN favorite_talkgroups ft ON ft.favorite_id = f.id \
                 LEFT JOIN talkgroups t ON t.id = ft.talkgroup_id \
                 LEFT JOIN systems s ON s.id = t.system_id \
                 GROUP BY f.name ORDER BY f.name",
            )
            .fetch_all(&mut conn)
            .await?;
            for (name, talkgroups) in rows {
                println!("{name}\t{}", talkgroups.join(" "));
            }
        }
        Favorites::Set(name, talkgroups) => {
            let mut ids = Vec::new();
            for text in &talkgroups {
                let (system, number) =
                    talkgroup_name(text).ok_or_else(|| format!("{text} is not SYSTEM/NUMBER"))?;
                let id: Option<i32> = sqlx::query_scalar(
                    "SELECT t.id FROM talkgroups t JOIN systems s ON s.id = t.system_id \
                     WHERE s.name = $1 AND t.number = $2",
                )
                .bind(system)
                .bind(number)
                .fetch_optional(&mut conn)
                .await?;
                ids.push(id.ok_or_else(|| format!("there is no talkgroup {text}"))?);
            }
            favorites::set(&mut conn, &name, &ids).await?;
            println!("{name} holds {} talkgroups", ids.len());
        }
        Favorites::Remove(name) => {
            favorites::remove(&mut conn, &name).await?;
            println!("{name} is removed");
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn streets_command(command: Streets) -> CommandResult {
    // Every file is read before the old list is replaced: a wrong one ends
    // the import, and the old list stays.
    let blocks = match &command {
        Streets::Show => None,
        Streets::Import(files) => {
            let mut blocks = Vec::new();
            for file in files {
                let read = std::fs::read(file).map_err(|error| error.to_string());
                let found = read.and_then(|data| streets::read_dbf(&data));
                blocks.extend(found.map_err(|why| format!("{}: {why}", file.display()))?);
            }
            Some(blocks)
        }
        Streets::Remove => Some(Vec::new()),
    };
    let mut conn = connect().await?;
    if let Some(blocks) = blocks {
        streets::replace(&mut conn, &blocks).await?;
    }
    match streets::held(&mut conn).await? {
        (0, _) => println!("no street list: street names stay as heard"),
        (names, sides) => println!("{names} streets, {sides} sides of blocks"),
    }
    Ok(ExitCode::SUCCESS)
}

/// `scannerpulse recorder ...`. Root checks a new folder as the service
/// account, since ingest runs as that account.
async fn recorder_command(command: RecorderCommand) -> CommandResult {
    let mut conn = connect().await?;
    match command {
        RecorderCommand::List => {
            let zone = settings::load(&mut conn).await?.time_zone;
            let since = recorders::start_of_day(chrono::Utc::now(), zone);
            for r in recorders::list(&mut conn, since).await? {
                let state = match (r.state, r.bringing_in) {
                    (recorders::State::Watched, _) => "watched",
                    (recorders::State::Paused, _) => "paused",
                    (recorders::State::Asked, false) => "when asked",
                    (recorders::State::Asked, true) => "when asked, bringing in",
                };
                let last = r.last_file.map_or("never".to_string(), |at| {
                    at.with_timezone(&zone)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                });
                println!(
                    "{}\t{state}\t{}\tnames give {}\tlast file {last}\ttoday {} filed, {} rejected, {} duplicates removed, {} staged, {} waiting",
                    r.name,
                    r.folder,
                    r.name_time.as_str(),
                    r.filed_today,
                    r.rejected_today,
                    r.duplicates_today,
                    r.staged_today,
                    r.waiting
                );
                for host in r.hosts.iter().filter(|h| !h.ok) {
                    println!(
                        "  on {}: {}",
                        host.host,
                        host.problem.as_deref().unwrap_or("cannot be listed")
                    );
                }
            }
        }
        RecorderCommand::Add {
            name,
            folder,
            asked,
        } => {
            let root = rustix::process::geteuid().is_root();
            let id = recorders::add(&mut conn, &name, &folder, asked, |folder| {
                let real = recorders::check_here(folder)?;
                if root {
                    recorders::reach_as(scannerpulse::setup::steps::ACCOUNT, &real)?;
                }
                Ok(real)
            })
            .await?;
            println!(
                "added the recorder {name} (id {id}), {}; every running ingest picks it up within a few seconds",
                if asked {
                    "taken in when asked: `scannerpulse recorder bring-in NAME` takes the files it holds"
                } else {
                    "watched"
                }
            );
        }
        RecorderCommand::Change { change, name } => {
            let id = recorders::find(&mut conn, &name).await?;
            recorders::change(&mut conn, id, change).await?;
            println!(
                "{}",
                match change {
                    recorders::Change::Watch =>
                        format!("{name} is watched: its files are taken as they arrive"),
                    recorders::Change::Ask =>
                        format!("{name} is taken in when asked: its files wait in its folder"),
                    recorders::Change::Pause =>
                        format!("{name} is paused: its files wait in its folder"),
                    recorders::Change::BringIn => format!(
                        "{name}'s files are brought in: those its folder holds now are filed within a few seconds"
                    ),
                    recorders::Change::Remove => format!(
                        "{name} is removed: its files stay in its folder, its calls stay in the archive"
                    ),
                    recorders::Change::NameTime(name_time) => format!(
                        "{name}'s file names are read as the calls' {}s: files filed from now on start so; calls filed before keep their times",
                        name_time.as_str()
                    ),
                }
            );
        }
        RecorderCommand::Preview { name } => {
            let zone = settings::load(&mut conn).await?.time_zone;
            let id = recorders::find(&mut conn, &name).await?;
            let seen = scannerpulse::preview::preview(&mut conn, id, zone).await?;
            let c = &seen.counts;
            println!(
                "{name}: {} files in its folder, {} read; nothing is changed",
                seen.files,
                seen.sample.len()
            );
            println!(
                "{} filed ({} new talkgroups, {} placeholders named, {} name proposals), {} replacing a shorter recording, {} duplicates deleted, {} staged, {} rejected, {} cannot be read now",
                c.filed + c.new_talkgroup + c.named + c.proposal,
                c.new_talkgroup,
                c.named,
                c.proposal,
                c.replaces,
                c.duplicate,
                c.staged,
                c.rejected,
                c.unreadable
            );
            for file in &seen.sample {
                let at = file.started_at.map_or("?".to_string(), |at| {
                    at.with_timezone(&zone)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                });
                let talkgroup = match (file.talkgroup, &file.talkgroup_name) {
                    (Some(number), Some(name)) => format!("{number} {name:?}"),
                    _ => "-".to_string(),
                };
                let radio = match (file.radio_id, &file.radio_alias) {
                    (Some(id), Some(alias)) => format!("{id} {alias}"),
                    (Some(id), None) => id.to_string(),
                    (None, Some(alias)) => alias.clone(),
                    (None, None) => "-".to_string(),
                };
                println!(
                    "{at}\t{}/{}\t{talkgroup}\t{radio}\t{}\t{}\t{}",
                    file.system.as_deref().unwrap_or("-"),
                    file.site.as_deref().unwrap_or("-"),
                    file.duration_ms.map_or("-".to_string(), |ms| format!(
                        "{:.1} s",
                        f64::from(ms) / 1000.0
                    )),
                    file.verdict,
                    file.rel_path
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `scannerpulse names ...` and `scannerpulse staging ...`.
async fn waiting_command(command: Waiting) -> CommandResult {
    let mut conn = connect().await?;
    let day = |at: chrono::DateTime<chrono::Utc>| at.format("%Y-%m-%d %H:%M UTC").to_string();
    match command {
        Waiting::Names => {
            for p in names::proposals(&mut conn).await? {
                println!(
                    "{}/{}\t{:?} -> {:?}\t{} calls from {}\tfirst {}, last {}",
                    p.system,
                    p.number,
                    p.current,
                    p.proposed,
                    p.calls,
                    p.recorders.join(", "),
                    day(p.first_seen),
                    day(p.last_seen)
                );
            }
        }
        Waiting::Approve { talkgroup, name } => {
            let id = talkgroup_id(&mut conn, &talkgroup).await?;
            names::approve(&mut conn, id, &name).await?;
            println!(
                "{talkgroup} is {name:?}; its files keep the old name until \
                 `talkgroup correct {talkgroup}` runs"
            );
        }
        Waiting::Dismiss { talkgroup, name } => {
            let id = talkgroup_id(&mut conn, &talkgroup).await?;
            names::dismiss(&mut conn, id, &name).await?;
            println!("{name:?} is dismissed for {talkgroup}: that spelling is ignored from now on");
        }
        Waiting::Staging => {
            for u in names::unknown_systems(&mut conn).await? {
                println!(
                    "{}\t{} files from {}\tfirst {}, last {}\ttalkgroups {}",
                    u.system,
                    u.files,
                    u.recorders.join(", "),
                    day(u.first_seen),
                    day(u.last_seen),
                    u.talkgroups.join("; ")
                );
            }
        }
        Waiting::NewSystem { system } => {
            names::new_system(&mut conn, &system).await?;
            println!("{system} is a new system: its staged files are filed within a few seconds");
        }
        Waiting::Map { system, to } => {
            names::map_system(&mut conn, &system, &to).await?;
            println!(
                "{system} is {to} from now on: its staged files are filed under {to} within a few \
                 seconds, and wait for `talkgroup correct`"
            );
        }
        Waiting::Discard { system, confirm } => {
            let confirm = typed(
                confirm,
                "type the system's name to delete its staged files: ",
            )?;
            let discarded = names::discard(&mut conn, &system, &confirm).await?;
            println!("{discarded} staged files of {system} are deleted");
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn transcription_command(command: Command) -> CommandResult {
    let mut conn = connect().await?;
    match command {
        Command::Talkgroups => {
            for t in talkgroups::list(&mut conn).await? {
                println!(
                    "{}/{}\t{}\t{}{}",
                    t.system,
                    t.number,
                    if t.transcribe { "on" } else { "off" },
                    t.name,
                    if t.streets { "" } else { "\tstreet list off" }
                );
            }
        }
        Command::TalkgroupSwitch {
            switch,
            talkgroup,
            on,
        } => {
            let (system, number) =
                talkgroup_name(&talkgroup).ok_or("write the talkgroup as SYSTEM/NUMBER")?;
            let id = talkgroups::find(&mut conn, system, number)
                .await?
                .ok_or_else(|| format!("there is no talkgroup {talkgroup}"))?;
            talkgroups::set(&mut conn, switch, id, on).await?;
            println!(
                "{} is {} for {talkgroup}'s new calls",
                switch.words(),
                if on { "on" } else { "off" }
            );
        }
        Command::TalkgroupRename { talkgroup, name } => {
            if let Some(problem) = talkgroups::name_problem(&name) {
                return Err(problem.into());
            }
            let (system, number) =
                talkgroup_name(&talkgroup).ok_or("write the talkgroup as SYSTEM/NUMBER")?;
            let id = talkgroups::find(&mut conn, system, number)
                .await?
                .ok_or_else(|| format!("there is no talkgroup {talkgroup}"))?;
            match talkgroups::rename(&mut conn, id, &name).await? {
                talkgroups::Renamed::Done {
                    files_correct: true,
                } => {
                    println!("{talkgroup} is {name:?}; it has no calls to correct")
                }
                talkgroups::Renamed::Done { .. } => println!(
                    "{talkgroup} is {name:?}; its files keep the old name until \
                     `talkgroup correct {talkgroup}` runs"
                ),
                talkgroups::Renamed::Same => println!("{talkgroup} has that name already"),
                talkgroups::Renamed::Taken(_, other) => {
                    return Err(format!(
                        "{other} has that name already: merge into it with \
                         `talkgroup merge {talkgroup} --into {other}`"
                    )
                    .into());
                }
                talkgroups::Renamed::NoSuch => {
                    return Err(format!("there is no talkgroup {talkgroup}").into());
                }
            }
        }
        Command::Uncorrected => {
            for t in talkgroups::uncorrected(&mut conn).await? {
                println!(
                    "{}/{}\t{} calls\t{}\t(files: {})",
                    t.system,
                    t.number,
                    t.calls,
                    t.name,
                    t.files_name.as_deref().unwrap_or("?")
                );
            }
        }
        Command::RetryFailed => {
            let retried = scannerpulse::queue::retry_failed(&mut conn).await?;
            println!("{retried} failed calls are back in the queue");
        }
        _ => unreachable!("only the transcription commands come here"),
    }
    Ok(ExitCode::SUCCESS)
}

/// The id of a talkgroup written SYSTEM/NUMBER.
async fn talkgroup_id(conn: &mut sqlx::PgConnection, written: &str) -> Result<i32, String> {
    let (system, number) = talkgroup_name(written).ok_or("write the talkgroup as SYSTEM/NUMBER")?;
    talkgroups::find(&mut *conn, system, number)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("there is no talkgroup {written}"))
}

/// The confirmation given, or the line typed after `question`.
/// The word a prompt asks for, in bold yellow on a terminal so that it stands
/// out from the question; plain when the output is not a terminal or
/// `NO_COLOR` is set.
fn word_to_type(word: &str) -> String {
    use std::io::IsTerminal;
    highlighted(
        word,
        std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    )
}

fn highlighted(word: &str, color: bool) -> String {
    if color {
        format!("\u{1b}[1;33m{word}\u{1b}[0m")
    } else {
        word.to_string()
    }
}

fn typed(given: Option<String>, question: &str) -> std::io::Result<String> {
    if let Some(given) = given {
        return Ok(given);
    }
    print!("{question}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(answer.trim_end_matches(['\n', '\r']).to_string())
}

/// Waits for the job to end, printing its message as it changes. It runs
/// where ingest runs; an interrupt ends the wait, not the job.
async fn follow(
    conn: &mut sqlx::PgConnection,
    id: i64,
) -> Result<scannerpulse::jobs::Job, Box<dyn std::error::Error>> {
    let mut said = String::new();
    loop {
        let job = scannerpulse::jobs::get(&mut *conn, id)
            .await?
            .ok_or("the job is gone")?;
        if job.message != said {
            println!("  {}", job.message);
            said.clone_from(&job.message);
        }
        if !matches!(job.state.as_str(), "queued" | "running") {
            return Ok(job);
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn storage_command(command: StorageCommand) -> CommandResult {
    use scannerpulse::setup::folders::size;
    use scannerpulse::{moves, storage};
    let mut conn = connect().await?;
    match command {
        StorageCommand::List => {
            let zone = settings::load(&mut conn).await?.time_zone;
            let counts = storage::counts(&mut conn).await?;
            let day = |at: Option<chrono::DateTime<Utc>>| {
                at.map_or("-".to_string(), |at| {
                    at.with_timezone(&zone).format("%Y-%m-%d").to_string()
                })
            };
            for l in storage::list(&mut conn).await? {
                let kind = match (l.primary, l.mode.as_str()) {
                    (true, _) => "the main archive: new calls are filed here",
                    (false, "managed") => "calls are moved into it",
                    _ => "read-only",
                };
                let mut line = format!("{}\t{}\t{kind}", l.name, l.root);
                match counts.iter().find(|c| c.location_id == l.id) {
                    Some(c) => {
                        line.push_str(&format!(
                            "\t{} calls, {} to {}",
                            c.calls,
                            day(c.first_call),
                            day(c.last_call)
                        ));
                        if let Some(bytes) =
                            storage::bytes_about(Path::new(&l.root), &c.sample, c.calls)
                        {
                            line.push_str(&format!(", about {}", size(bytes as u64)));
                        }
                    }
                    None => line.push_str("\tno call"),
                }
                println!("{line}");
                for h in &l.hosts {
                    match (h.ok, h.free_bytes, h.total_bytes) {
                        (true, Some(free), Some(total)) => println!(
                            "  on {}: usable, {} free of {}",
                            h.host,
                            size(free as u64),
                            size(total as u64)
                        ),
                        _ => println!(
                            "  on {}: {}",
                            h.host,
                            h.problem.as_deref().unwrap_or("cannot be used")
                        ),
                    }
                }
            }
        }
        StorageCommand::Add { name, folder } => {
            let root = rustix::process::geteuid().is_root();
            let backups = std::env::var_os("SCANNERPULSE_BACKUPS").map(PathBuf::from);
            let id = storage::add(&mut conn, &name, &folder, backups.as_deref(), |folder| {
                let real = storage::check_here(folder, &name)?;
                if root {
                    recorders::reach_as(scannerpulse::setup::steps::ACCOUNT, &real)?;
                }
                Ok(real)
            })
            .await?;
            println!(
                "added the location {name} (id {id}); every running ingest checks it within a minute, and calls can be moved into it once each can use it"
            );
        }
        StorageCommand::Remove { name } => {
            let id = storage::find(&mut conn, &name).await?;
            storage::remove(&mut conn, id).await?;
            println!("removed the location {name}; its folder is left as it is");
        }
        StorageCommand::Move {
            from,
            until,
            to,
            confirm,
        } => {
            let zone = settings::load(&mut conn).await?.time_zone;
            let preview = moves::preview(&mut conn, &to, from, until, zone).await?;
            let held: Vec<String> = preview
                .held
                .iter()
                .map(|h| format!("{} in {}", h.calls, h.location))
                .collect();
            println!(
                "{} calls of {from} to {until} would move into {to} ({}){}{}",
                preview.calls,
                held.join(", "),
                preview
                    .bytes_about
                    .map_or(String::new(), |b| format!(", about {}", size(b as u64))),
                preview.free_bytes.map_or(String::new(), |f| format!(
                    "; {to} has {} free",
                    size(f as u64)
                ))
            );
            if let Some(why) = preview.refused {
                return Err(why.into());
            }
            let confirm = typed(
                confirm,
                &format!(
                    "there is no undo; type {} to start: ",
                    word_to_type(moves::CONFIRM)
                ),
            )?;
            let (job, preview) = moves::start(
                &mut conn,
                &to,
                from,
                until,
                zone,
                &confirm,
                &command_line_user(),
            )
            .await?;
            println!(
                "job {job} is started: move {} calls into {to}; `scannerpulse jobs show {job}` follows it",
                preview.calls
            );
        }
        StorageCommand::PurgeBefore { before, confirm } => {
            let zone = settings::load(&mut conn).await?.time_zone;
            let preview = scannerpulse::purges::preview(&mut conn, before, zone).await?;
            for held in &preview.held {
                println!(
                    "  {}: {} calls{}",
                    held.location,
                    held.calls,
                    if held.read_only {
                        "; read-only: only their records go, their files stay".to_string()
                    } else {
                        held.bytes_about
                            .map_or(String::new(), |b| format!(", about {}", size(b as u64)))
                    }
                );
            }
            println!(
                "{} calls before {before} would be deleted, and their files for good{}",
                preview.calls,
                preview
                    .bytes_about
                    .map_or(String::new(), |b| format!(" (about {})", size(b as u64)))
            );
            if let Some(why) = preview.refused {
                return Err(why.into());
            }
            let confirm = typed(
                confirm,
                &format!(
                    "there is no undo; type {} to start: ",
                    word_to_type(&before.to_string())
                ),
            )?;
            let (job, preview) = scannerpulse::purges::start(
                &mut conn,
                before,
                zone,
                &confirm,
                &command_line_user(),
            )
            .await?;
            println!(
                "job {job} is started: purge {} calls before {before}; `scannerpulse jobs show {job}` follows it",
                preview.calls
            );
        }
        StorageCommand::Import {
            name,
            folder,
            review: true,
            ..
        } => {
            use scannerpulse::imports;
            let job =
                imports::start_review(&mut conn, &name, &folder, &command_line_user()).await?;
            println!(
                "job {job} reviews {} where ingest runs; it writes nothing",
                folder.display()
            );
            let ended = follow(&mut conn, job).await?;
            if ended.state != "done" {
                return Err(ended.message.into());
            }
            let review = imports::review(&mut conn, job)
                .await?
                .ok_or("the review has no answer")?;
            print!("{}", imports::review_text(&review));
        }
        StorageCommand::Import {
            name,
            folder,
            offset,
            name_time,
            ..
        } => {
            use scannerpulse::imports;
            let (job, started) = imports::start(
                &mut conn,
                &name,
                &folder,
                offset,
                name_time,
                &command_line_user(),
            )
            .await?;
            println!(
                "job {job} is started: import {} as {name}{}, its times moved by {}; `scannerpulse jobs show {job}` follows it",
                folder.display(),
                if started.again {
                    " again, taking only the files it has not taken"
                } else {
                    ""
                },
                imports::offset_text(started.offset)
            );
        }
        StorageCommand::Consolidate { name, confirm } => {
            use scannerpulse::consolidate;
            let preview = consolidate::preview(&mut conn, &name).await?;
            println!(
                "{} calls of {name} would be copied into the main archive{}{}; {name}'s own files stay as they are",
                preview.calls,
                preview
                    .bytes_about
                    .map_or(String::new(), |b| format!(", about {}", size(b as u64))),
                preview.free_bytes.map_or(String::new(), |f| format!(
                    "; the main archive has {} free",
                    size(f as u64)
                ))
            );
            if let Some(why) = preview.refused {
                return Err(why.into());
            }
            let confirm = typed(
                confirm,
                &format!("type {} to start: ", word_to_type(consolidate::CONFIRM)),
            )?;
            let (job, preview) =
                consolidate::start(&mut conn, &name, &confirm, &command_line_user()).await?;
            println!(
                "job {job} is started: copy {} calls of {name} into the main archive; `scannerpulse jobs show {job}` follows it",
                preview.calls
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn data_command(command: Data) -> CommandResult {
    let mut conn = connect().await?;
    let by = command_line_user();
    let (job, what) = match command {
        Data::Correct { talkgroup, confirm } => {
            let id = talkgroup_id(&mut conn, &talkgroup).await?;
            let preview = scannerpulse::data::correct_preview(&mut conn, id).await?;
            println!(
                "{talkgroup} {:?}: {} files to correct; {} in read-only locations stay as they are",
                preview.talkgroup.name, preview.calls, preview.read_only
            );
            let confirm = typed(confirm, "type the talkgroup's name to start: ")?;
            let (job, count) =
                scannerpulse::data::start_correct(&mut conn, id, &confirm, &by).await?;
            (job, format!("correct {count} files"))
        }
        Data::Merge {
            talkgroup,
            into,
            confirm,
        } => {
            let from = talkgroup_id(&mut conn, &talkgroup).await?;
            let to = talkgroup_id(&mut conn, &into).await?;
            let preview = scannerpulse::data::merge_preview(&mut conn, from, to).await?;
            println!(
                "{talkgroup} {:?} goes into {into} {:?}: {} calls move, then their files are corrected",
                preview.from.name, preview.into.name, preview.calls
            );
            let confirm = typed(
                confirm,
                "type the name of the talkgroup that goes, to start: ",
            )?;
            let (job, count) =
                scannerpulse::data::start_merge(&mut conn, from, to, &confirm, &by).await?;
            (job, format!("merge {count} calls into {into}"))
        }
        Data::Purge { talkgroup, confirm } => {
            let id = talkgroup_id(&mut conn, &talkgroup).await?;
            let preview = scannerpulse::data::purge_preview(&mut conn, id).await?;
            println!(
                "{talkgroup} {:?}: {} calls are deleted, their files kept in {}; {} in read-only locations lose only their records",
                preview.talkgroup.name,
                preview.calls,
                preview
                    .holding_path
                    .as_deref()
                    .unwrap_or("(purge.holding_path is not set)"),
                preview.read_only
            );
            let confirm = typed(confirm, "type the talkgroup's name to start: ")?;
            let (job, count) =
                scannerpulse::data::start_purge(&mut conn, id, &confirm, &by).await?;
            (job, format!("purge {count} calls"))
        }
        Data::Identify { confirm } => {
            let preview = scannerpulse::data::identify_preview(&mut conn).await?;
            println!(
                "{} calls filed without a talkgroup get the one their file name names ({} talkgroups, {} of them new, named Unidentified NUMBER until a recorder sends a name); their files are then corrected; {} calls give no system or no number and stay as they are",
                preview.calls, preview.talkgroups, preview.new_talkgroups, preview.left
            );
            let confirm = typed(
                confirm,
                &format!(
                    "type {} to start: ",
                    word_to_type(scannerpulse::data::IDENTIFY_CONFIRM)
                ),
            )?;
            let (job, count) = scannerpulse::data::start_identify(&mut conn, &confirm, &by).await?;
            (job, format!("identify {count} calls"))
        }
        Data::Retime {
            recorder,
            days,
            names_end,
            undo,
            confirm,
        } => {
            let id = scannerpulse::retime::recorder(&mut conn, &recorder).await?;
            if undo {
                let moved = scannerpulse::retime::undo_count(&mut conn, id).await?;
                println!(
                    "{moved} calls of {recorder} that a retime moved are put back where they were"
                );
                let confirm = typed(
                    confirm,
                    &format!(
                        "type {} to start: ",
                        word_to_type(scannerpulse::retime::UNDO_CONFIRM)
                    ),
                )?;
                let (job, count) =
                    scannerpulse::retime::start_undo(&mut conn, id, &confirm, &by).await?;
                (job, format!("undo {count} moves"))
            } else {
                if !names_end {
                    return Err(
                        "say that the recorder's file names gave the calls' end times: --names end"
                            .into(),
                    );
                }
                let zone = settings::load(&mut conn).await?.time_zone;
                let preview = scannerpulse::retime::preview(&mut conn, id, zone, days).await?;
                let range = match (preview.first_day, preview.last_day) {
                    (Some(first), Some(last)) => format!(" ({first} to {last})"),
                    _ => String::new(),
                };
                let example = preview
                    .sample
                    .first()
                    .map(|(call, old, new)| {
                        format!(
                            "; e.g. call {call} {} -> {}",
                            old.with_timezone(&zone).format("%Y-%m-%d %H:%M:%S"),
                            new.with_timezone(&zone).format("%Y-%m-%d %H:%M:%S")
                        )
                    })
                    .unwrap_or_default();
                println!(
                    "{} calls of {recorder} are stored at their file name's time and move back by their length{range}; {} are left as they are; {} have no length and stay{example}",
                    preview.moves, preview.left, preview.no_length
                );
                let confirm = typed(
                    confirm,
                    &format!(
                        "type {} to start: ",
                        word_to_type(scannerpulse::retime::RETIME_CONFIRM)
                    ),
                )?;
                let (job, count) =
                    scannerpulse::retime::start(&mut conn, id, days, true, &confirm, &by).await?;
                (job, format!("retime {count} calls"))
            }
        }
    };
    println!("job {job} is started: {what}; `scannerpulse jobs show {job}` follows it");
    Ok(ExitCode::SUCCESS)
}

async fn traffic_command() -> CommandResult {
    let mut conn = connect().await?;
    let zone = settings::load(&mut conn).await?.time_zone;
    let report = scannerpulse::reports::traffic(&mut conn, zone, Utc::now()).await?;
    println!(
        "{} calls in the {} days before today ({} weekdays, {} weekend days), times in {}",
        report.calls, report.days, report.weekdays, report.weekend_days, report.time_zone
    );
    for (name, windows) in [
        ("weekdays", &report.quietest_weekday),
        ("weekends", &report.quietest_weekend),
    ] {
        println!("quietest hours on {name}:");
        for w in windows {
            println!(
                "  {} to {}: {:.1} calls a day",
                w.start, w.end, w.calls_per_day
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn status_command() -> CommandResult {
    let url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is not set")?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(CONNECT_TIMEOUT)
        .connect_with(scannerpulse::primary::options(&url).await?)
        .await?;
    let status = scannerpulse::status::read(&pool).await?;
    println!("{}", serde_json::to_string_pretty(&status)?);
    Ok(ExitCode::SUCCESS)
}

/// Who started a job from the command line: "<account> on <machine>".
fn command_line_user() -> String {
    scannerpulse::audit::command_actor()
}

fn job_line(job: &jobs::Job) -> String {
    let progress = match job.total {
        Some(total) => format!("{} of {total}", job.done),
        None => job.done.to_string(),
    };
    format!(
        "{}\t{}\t{}\t{progress}\t{}\t{}",
        job.id, job.kind, job.state, job.started_by, job.message
    )
}

async fn jobs_command(command: Jobs) -> CommandResult {
    let mut conn = connect().await?;
    match command {
        Jobs::List => {
            for job in jobs::list(&mut conn, web::JOBS_LISTED).await? {
                println!("{}", job_line(&job));
            }
        }
        Jobs::Show(id) => {
            let job = jobs::get(&mut conn, id)
                .await?
                .ok_or(jobs::JobError::NoSuch(id))?;
            println!("{}", serde_json::to_string_pretty(&job)?);
        }
        Jobs::Stop(id) => match jobs::stop(&mut conn, id, &command_line_user()).await? {
            jobs::Stopped::Now => println!("job {id} is stopped"),
            jobs::Stopped::AfterStep => println!("job {id} stops after its current step"),
        },
        Jobs::Queue {
            talkgroup,
            from,
            to,
            again,
            yes,
        } => {
            let talkgroup_id = match &talkgroup {
                None => None,
                Some(text) => {
                    let (system, number) =
                        talkgroup_name(text).ok_or("write the talkgroup as SYSTEM/NUMBER")?;
                    let id: Option<i32> = sqlx::query_scalar(
                        "SELECT t.id FROM talkgroups t JOIN systems s ON s.id = t.system_id \
                         WHERE s.name = $1 AND t.number = $2",
                    )
                    .bind(system)
                    .bind(number)
                    .fetch_optional(&mut conn)
                    .await?;
                    Some(id.ok_or_else(|| format!("there is no talkgroup {text}"))?)
                }
            };
            let day = |text: &Option<String>| -> Result<Option<NaiveDate>, String> {
                text.as_deref()
                    .map(|t| {
                        NaiveDate::parse_from_str(t, "%Y-%m-%d")
                            .map_err(|_| format!("{t} is not a day such as 2031-01-15"))
                    })
                    .transpose()
            };
            let past =
                jobs::queue_plan(&mut conn, talkgroup_id, day(&from)?, day(&to)?, again).await?;
            let count = scannerpulse::queue::count_past(&mut conn, &past).await?;
            let which = talkgroup
                .as_deref()
                .unwrap_or("the talkgroups whose transcription is on");
            let tried = if again {
                "were never tried or were transcribed by a machine (the machine text they have \
                 is kept in transcripts_replaced)"
            } else {
                "were never tried"
            };
            println!(
                "{count} calls of {which} {tried} and are at least {} ms long",
                past.min_ms
            );
            if count == 0 {
                return Ok(ExitCode::SUCCESS);
            }
            if !yes && !confirm(&format!("start a job to queue {count} calls? [y/N] "))? {
                println!("no job was started");
                return Ok(ExitCode::SUCCESS);
            }
            let (id, _) = jobs::start_queue(&mut conn, &past, &command_line_user()).await?;
            println!("job {id} is started; `scannerpulse jobs show {id}` follows it");
        }
        Jobs::AsrRun {
            set,
            server,
            model,
            prompt_file,
            api,
            locale,
        } => {
            let prompt = match prompt_file {
                None => None,
                Some(file) => Some(
                    std::fs::read_to_string(&file)
                        .map_err(|error| format!("{file}: {error}"))?
                        .trim()
                        .to_string(),
                ),
            };
            let (id, count) = jobs::start_asr_run(
                &mut conn,
                &set,
                &server,
                &model,
                prompt,
                api.as_deref(),
                locale.as_deref(),
                &command_line_user(),
            )
            .await?;
            println!(
                "job {id} is started: {count} labeled calls; `scannerpulse jobs show {id}` follows it"
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn viewers() -> CommandResult {
    let mut conn = connect().await?;
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT host, address, COALESCE(admin, '-'), \
                to_char(connected_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), \
                user_agent \
         FROM viewers WHERE seen_at >= now() - make_interval(secs => $1) ORDER BY connected_at",
    )
    .bind(f64::from(web::viewers::STALE_SECONDS))
    .fetch_all(&mut conn)
    .await?;
    for (host, address, admin, connected_at, user_agent) in rows {
        // The browser's description is the visitor's own text: control
        // characters are not printed.
        let user_agent: String = user_agent.chars().filter(|c| !c.is_control()).collect();
        println!("{host}\t{address}\t{admin}\t{connected_at}\t{user_agent}");
    }
    Ok(ExitCode::SUCCESS)
}

/// A new password, typed twice. From a terminal the typing is not shown;
/// otherwise the first two lines of the input are read.
fn new_password() -> Result<String, Box<dyn std::error::Error>> {
    let first = read_secret("new password: ")?;
    accounts::check_password(&first)?;
    let second = read_secret("again: ")?;
    if first != second {
        return Err("the two passwords differ".into());
    }
    Ok(first)
}

fn read_secret(prompt: &str) -> std::io::Result<String> {
    use std::io::IsTerminal;
    let terminal = std::io::stdin().is_terminal();
    let stty = |arg: &str| {
        std::process::Command::new("stty")
            .arg(arg)
            .stdin(std::process::Stdio::inherit())
            .status()
    };
    if terminal {
        eprint!("{prompt}");
        std::io::stderr().flush()?;
        stty("-echo")?;
    }
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    if terminal {
        let _ = stty("echo");
        eprintln!();
    }
    read?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

async fn asr(command: Asr) -> CommandResult {
    let mut conn = connect().await?;
    if !settings::load_improvement(&mut conn).await?.enabled {
        return Err(
            "the improvement module is off: set improvement_module.enabled to true first".into(),
        );
    }
    match command {
        Asr::Sample {
            set,
            talkgroups,
            calls,
            days,
            min_seconds,
            seed,
            yes,
        } => {
            asr_sample(
                &mut conn,
                &set,
                &talkgroups,
                &calls,
                &days,
                min_seconds.as_deref(),
                seed.as_deref(),
                yes,
            )
            .await
        }
        Asr::Todo { set } => asr_todo(&mut conn, &set).await,
        Asr::Report { set } => asr_report(&mut conn, &set).await,
        Asr::Sets => {
            for set in scannerpulse::evaluation::sets(&mut conn).await? {
                println!(
                    "{}\t{} calls\t{} labeled\t{} runs",
                    set.set, set.size, set.labeled, set.runs
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Asr::Run {
            set,
            server,
            model,
            prompt_file,
            api,
            locale,
        } => {
            asr_run(
                &mut conn,
                &set,
                &server,
                &model,
                prompt_file.as_deref(),
                api.as_deref(),
                locale.as_deref(),
            )
            .await
        }
    }
}

/// The talkgroups of a list file: one SYSTEM/NUMBER a line; empty lines and
/// lines that start with # are skipped, and a talkgroup listed twice counts once.
fn talkgroup_list(text: &str) -> Result<Vec<(String, i64)>, String> {
    let mut list: Vec<(String, i64)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (system, number) = talkgroup_name(line)
            .ok_or_else(|| format!("line {}: {line:?} is not SYSTEM/NUMBER", n + 1))?;
        if !list.iter().any(|(s, t)| s == system && *t == number) {
            list.push((system.to_string(), number));
        }
    }
    if list.is_empty() {
        return Err("the file lists no talkgroup".into());
    }
    Ok(list)
}

#[allow(clippy::too_many_arguments)]
async fn asr_sample(
    conn: &mut PgConnection,
    set: &str,
    file: &str,
    calls: &str,
    days: &str,
    min_seconds: Option<&str>,
    seed: Option<&str>,
    yes: bool,
) -> CommandResult {
    let calls: usize = calls
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or("--calls is a whole number from 1 up")?;
    let days: u32 = days
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or("--days is a whole number from 1 up")?;
    let min_seconds: f64 = match min_seconds {
        None => 0.0,
        Some(text) => text
            .parse()
            .ok()
            .filter(|s: &f64| s.is_finite() && *s >= 0.0 && *s < 86_400.0)
            .ok_or("--min-seconds is a number of seconds from 0 up")?,
    };
    let seed: i64 = match seed {
        None => 1,
        Some(text) => text.parse().map_err(|_| "--seed is a whole number")?,
    };
    let text = std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
    let talkgroups = talkgroup_list(&text).map_err(|why| format!("{file}: {why}"))?;
    let zone = settings::load(&mut *conn).await?.time_zone;
    // Never shorter than what transcription takes: a shorter call has no
    // machine output to score.
    let mut min_ms = (min_seconds * 1000.0).round() as i32;
    if let Some(transcription) = settings::load_transcription(&mut *conn).await? {
        min_ms = min_ms.max(transcription.min_duration_ms);
    }
    let size = evaluation::set_size(&mut *conn, set).await?;
    if size > 0
        && !yes
        && !confirm(&format!(
            "replace the {size} calls of the set {set}? [y/N] "
        ))?
    {
        println!("nothing was drawn");
        return Ok(ExitCode::SUCCESS);
    }
    // A new set is drawn without asking.
    WENT_AHEAD.store(true, Ordering::Relaxed);
    let ask = Draw {
        set: set.to_string(),
        talkgroups,
        calls,
        days,
        min_ms,
        seed,
    };
    let drawn = evaluation::draw(conn, &ask, Utc::now(), zone).await?;
    for t in &drawn.talkgroups {
        let all = if t.drawn == t.eligible && t.drawn > 0 {
            " (all it had)"
        } else {
            ""
        };
        println!(
            "  {}/{}  {} of {} eligible{all}",
            t.system, t.number, t.drawn, t.eligible
        );
        if !t.transcribe {
            println!(
                "  note: transcription is off for {}/{}, so its new calls get no machine output",
                t.system, t.number
            );
        }
    }
    println!(
        "set {set}: {} calls from {} talkgroups, at least {min_ms} ms long, from the last {days} days (replaced {})",
        drawn.total(),
        drawn.talkgroups.iter().filter(|t| t.drawn > 0).count(),
        drawn.replaced
    );
    if drawn.total() < calls {
        println!(
            "only {} of the {calls} calls could be drawn: widen --days or lower --min-seconds",
            drawn.total()
        );
    }
    Ok(ExitCode::SUCCESS)
}

async fn asr_todo(conn: &mut PgConnection, set: &str) -> CommandResult {
    let zone = settings::load(&mut *conn).await?.time_zone;
    let size = evaluation::set_size(&mut *conn, set).await?;
    let list = evaluation::to_label(&mut *conn, set).await?;
    println!(
        "{} of the {size} calls of the set {set} have no person's text",
        list.len()
    );
    for call in &list {
        println!(
            "{}  {}  {}/{} {}  {:.1} s",
            call.call_id,
            call.started_at
                .with_timezone(&zone)
                .format("%Y-%m-%d %H:%M:%S"),
            call.system,
            call.number,
            call.talkgroup,
            f64::from(call.duration_ms.unwrap_or(0)) / 1000.0
        );
    }
    Ok(ExitCode::SUCCESS)
}

async fn asr_report(conn: &mut PgConnection, set: &str) -> CommandResult {
    let size = evaluation::set_size(&mut *conn, set).await?;
    if size == 0 {
        return Err(format!("there is no set {set}").into());
    }
    let labeled = accuracy::labeled(&mut *conn, set).await?;
    println!(
        "{} of the {size} calls of the set {set} have a person's text",
        labeled.len()
    );
    if labeled.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "production's first output: {}",
        accuracy::production(&labeled).summary()
    );
    for run in accuracy::runs(&mut *conn, set).await? {
        println!("{}", run_line(&run));
    }
    Ok(ExitCode::SUCCESS)
}

fn run_line(run: &Run) -> String {
    format!(
        "run of {}: {} at {}{}: WER {:.1}% on {} calls, {:.2} s per call",
        run.run_at.format("%Y-%m-%d %H:%M UTC"),
        run.model,
        run.server,
        if run.prompt.is_some() {
            " with a prompt"
        } else {
            ""
        },
        run.wer * 100.0,
        run.calls,
        run.seconds_per_call
    )
}

async fn asr_run(
    conn: &mut PgConnection,
    set: &str,
    server: &str,
    model: &str,
    prompt_file: Option<&str>,
    api: Option<&str>,
    locale: Option<&str>,
) -> CommandResult {
    let api = accuracy::candidate_api(server, api, locale)?;
    let prompt = match prompt_file {
        None => None,
        Some(file) => {
            let text = std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
            let text = text.trim().to_string();
            (!text.is_empty()).then_some(text)
        }
    };
    let production = settings::load_transcription(&mut *conn).await?;
    let labeled = accuracy::labeled(&mut *conn, set).await?;
    if labeled.is_empty() {
        return Err(format!("no call of the set {set} has a person's text yet").into());
    }
    let terms = production
        .as_ref()
        .map(|p| p.terms.clone())
        .unwrap_or_default();
    let candidate = Candidate {
        api,
        server,
        model,
        language: production.as_ref().and_then(|p| p.language.as_deref()),
        prompt: prompt.as_deref(),
        locale,
        terms: &terms,
        timeout: production
            .as_ref()
            .map_or(Duration::from_secs(120), |p| p.request_timeout),
    };
    let client = scannerpulse::asr::Client::new(scannerpulse::asr::Keys::from_env());
    let total = labeled.len();
    println!("{total} labeled calls of the set {set}, one at a time, to {server}");
    let tried = accuracy::try_candidate(&client, &labeled, &candidate, |n| {
        if n % 10 == 0 || n == total {
            println!("done {n} of {total}");
        }
    })
    .await;
    for (call, why) in &tried.skipped {
        println!("  call {call} skipped: {why}");
    }
    if let Some(why) = &tried.stopped {
        println!("stopped: {why}; nothing was kept");
        return Ok(ExitCode::FAILURE);
    }
    let (Some(wer), Some(seconds)) = (tried.candidate.wer(), tried.seconds_per_call()) else {
        println!("no call was scored; nothing was kept");
        return Ok(ExitCode::FAILURE);
    };
    println!("candidate: {}", tried.candidate.summary());
    println!("production, same calls: {}", tried.production.summary());
    println!("{seconds:.2} s per call");
    // The run may have outlasted the connection.
    *conn = connect().await?;
    // Production's speed is known from a kept run with its server and model.
    let earlier = accuracy::runs(&mut *conn, set).await?;
    let production_run = production.as_ref().and_then(|p| {
        earlier
            .iter()
            .rev()
            .find(|run| run.model == p.model && p.servers.iter().any(|s| s.url == run.server))
    });
    match production_run {
        Some(run) => println!(
            "production's seconds per call: {:.2} (run of {})",
            run.seconds_per_call,
            run.run_at.format("%Y-%m-%d %H:%M UTC")
        ),
        None => println!(
            "production's seconds per call: not measured; run asr run with production's server and model to measure it"
        ),
    }
    let run = Run {
        run_at: Utc::now(),
        server: server.to_string(),
        model: model.to_string(),
        prompt,
        calls: tried.candidate.calls as i32,
        wer: wer as f32,
        seconds_per_call: seconds as f32,
    };
    let id = accuracy::save_run(&mut *conn, set, &run).await?;
    println!("kept as run {id}");
    Ok(ExitCode::SUCCESS)
}

/// Asks a yes-or-no question on the terminal; anything but y or yes is no.
fn confirm(question: &str) -> std::io::Result<bool> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(answered_yes(&answer))
}

/// Whether an answer is yes: the command then goes ahead.
fn answered_yes(answer: &str) -> bool {
    let yes = matches!(answer.trim().to_lowercase().as_str(), "y" | "yes");
    if yes {
        WENT_AHEAD.store(true, Ordering::Relaxed);
    }
    yes
}

/// Each backup's outcome said; one that succeeded has its time kept and is
/// pushed.
async fn backups_taken(outcomes: scannerpulse::backup::Outcomes, database_url: &str) -> ExitCode {
    let mut failed = Vec::new();
    for (kind, outcome) in outcomes {
        match outcome {
            Ok(done) => {
                println!("{done}");
                backup_succeeded(kind, database_url).await;
            }
            Err(why) => failed.push(why),
        }
    }
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        eprintln!("backup: {}", failed.join("; "));
        ExitCode::FAILURE
    }
}

/// After a backup of `kind` succeeds: its time for the admin page, and its
/// push address, if the settings file has one. Neither fails the backup;
/// each says when it could not be done.
async fn backup_succeeded(kind: &str, database_url: &str) {
    use scannerpulse::log::warn;
    let not_kept = |why: String| {
        warn(format!(
            "backup: the {kind} backup's time was not kept: {why}"
        ))
    };
    match scannerpulse::primary::connect(database_url, CONNECT_TIMEOUT).await {
        Ok(mut conn) => {
            if let Err(error) = scannerpulse::backup::record(&mut conn, kind).await {
                not_kept(error.to_string());
            }
        }
        Err(why) => not_kept(why),
    }
    if let Some(var) = scannerpulse::backup::push_var(kind)
        && let Ok(url) = std::env::var(var)
        && let Err(error) = scannerpulse::backup::push(&url).await
    {
        warn(format!("backup: the {kind} push was not made: {error}"));
    }
}

/// Prints one JSON line per file. Exits 0 when every file was read.
fn read(zone: &str, files: &[String], end_named: bool) -> ExitCode {
    let name_time = if end_named {
        reader::NameTime::End
    } else {
        reader::NameTime::Start
    };
    let Ok(zone) = zone.parse::<chrono_tz::Tz>() else {
        eprintln!("read: {zone:?} is not a known time zone");
        return ExitCode::from(2);
    };
    let mut all_read = true;
    for file in files {
        let line = match reader::read_path(Path::new(file), zone, name_time) {
            Ok((call, _)) => call_json(file, &call),
            Err(ReadError::Rejected(why)) => {
                all_read = false;
                json!({"file": file, "rejected": why})
            }
            Err(ReadError::Io(error)) => {
                all_read = false;
                json!({"file": file, "error": error.to_string()})
            }
        };
        println!("{line}");
    }
    if all_read {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn call_json(file: &str, call: &FileCall) -> serde_json::Value {
    let d = &call.described;
    json!({
        "file": file,
        "started_at": call.started_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "time_how": match call.time_how {
            TimeHow::Plain => "plain",
            TimeHow::ByMtime => "by_mtime",
            TimeHow::EarlierDefault => "earlier_default",
            TimeHow::Gap => "gap",
        },
        "duration_ms": call.duration_ms,
        "file_mtime": call.file_mtime.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        "system": d.system,
        "site": d.site,
        "talkgroup": d.talkgroup.as_ref().map(|t| t.number),
        "talkgroup_name": d.talkgroup.as_ref().map(|t| &t.name),
        "title": d.title,
        "radio_id": d.radio_id,
        "radio_alias": d.radio_alias,
    })
}

/// Versions already applied; empty when the database has never been updated.
async fn applied(conn: &mut PgConnection) -> sqlx::Result<Vec<i64>> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(Vec::new());
    }
    sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success ORDER BY version")
        .fetch_all(&mut *conn)
        .await
}

#[cfg(test)]
mod tests {
    use super::{
        Admin, Asr, Change, Command, Data, DbCommand, DbMove, Favorites, Jobs, Joined, NodeCommand,
        RecorderCommand, Settings, StorageCommand, Streets, WENT_AHEAD, Waiting, answered_yes,
        as_typed, changes_something, highlighted, parse, recorders, records, run_to_end,
        talkgroup_list,
    };
    use scannerpulse::roles::Role;
    use scannerpulse::talkgroups;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_command_ends_though_a_read_of_a_hung_share_still_waits() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (answer, waits) = mpsc::channel::<()>();
        let (ended, ends) = mpsc::channel();
        std::thread::spawn(move || {
            let code = run_to_end(runtime, async move {
                // A read left waiting on a hung share, as a preview leaves one.
                let (started, running) = tokio::sync::oneshot::channel();
                tokio::task::spawn_blocking(move || {
                    let _ = started.send(());
                    let _ = waits.recv();
                });
                let _ = running.await;
                ExitCode::SUCCESS
            });
            let _ = ended.send(code);
        });
        let code = ends.recv_timeout(Duration::from_secs(5));
        let _ = answer.send(());
        assert_eq!(
            code,
            Ok(ExitCode::SUCCESS),
            "the command waited for the read"
        );
    }

    #[test]
    fn setup_takes_an_answers_file_and_a_dry_run_in_either_order() {
        assert_eq!(
            parse(&["setup"]),
            Some(Command::Setup {
                answers: None,
                dry_run: false
            })
        );
        assert_eq!(
            parse(&["setup", "--dry-run", "--answers", "a.env"]),
            Some(Command::Setup {
                answers: Some("a.env".into()),
                dry_run: true
            })
        );
        assert_eq!(parse(&["setup", "--answers"]), None);
        assert_eq!(parse(&["setup", "--dry-run", "--dry-run"]), None);
        assert_eq!(parse(&["setup", "now"]), None);
        assert_eq!(parse(&["backup"]), Some(Command::Backup));
        assert_eq!(parse(&["backup", "now"]), None);
    }

    #[test]
    fn the_second_command_adds_a_second_scannerpulse_machine() {
        assert_eq!(
            parse(&["second", "web2.example.org", "192.0.2.50/24"]),
            Some(Command::Change(Change::Second {
                name: "web2.example.org".into(),
                shared: Some("192.0.2.50/24".into()),
            }))
        );
        assert_eq!(
            parse(&["second", "web2.example.org"]),
            Some(Command::Change(Change::Second {
                name: "web2.example.org".into(),
                shared: None,
            }))
        );
    }

    #[test]
    fn the_tls_and_backups_commands_name_their_change() {
        assert_eq!(
            parse(&["tls", "install", "/root/site.pem", "/root/site.key"]),
            Some(Command::Change(Change::TlsInstall {
                cert: "/root/site.pem".into(),
                key: "/root/site.key".into(),
            }))
        );
        assert_eq!(
            parse(&["tls", "self"]),
            Some(Command::Change(Change::TlsSelf))
        );
        // The address carries a token: it is read from standard input, never
        // given as an argument (sudo logs arguments; ps shows them).
        assert!(matches!(
            parse(&["backups", "push", "dump"]),
            Some(Command::Change(Change::Push { .. }))
        ));
        assert!(matches!(
            parse(&["backups", "push", "dump", "off"]),
            Some(Command::Change(Change::Push { .. }))
        ));
        assert_eq!(
            parse(&[
                "backups",
                "push",
                "pgbackrest",
                "https://kuma.example.org/api/push/x"
            ]),
            None
        );
        assert_eq!(
            parse(&["backups", "location", "/srv/backups"]),
            Some(Command::Change(Change::Location("/srv/backups".into())))
        );
        assert_eq!(parse(&["tls", "install", "/root/site.pem"]), None);
        assert_eq!(
            parse(&[
                "tls",
                "letsencrypt",
                "web",
                "radio.example.org",
                "www.example.org"
            ]),
            Some(Command::Change(Change::LetsEncrypt {
                dns: false,
                names: vec!["radio.example.org".into(), "www.example.org".into()],
            }))
        );
        // The Cloudflare token is read like a push address, never an argument.
        assert_eq!(
            parse(&["tls", "letsencrypt", "dns-cloudflare", "radio.example.org"]),
            Some(Command::Change(Change::LetsEncrypt {
                dns: true,
                names: vec!["radio.example.org".into()],
            }))
        );
        assert_eq!(parse(&["tls", "letsencrypt", "web"]), None);
        assert_eq!(
            parse(&["tls", "letsencrypt", "http", "radio.example.org"]),
            None
        );
    }

    #[test]
    fn the_database_machines_commands_name_what_they_do() {
        assert_eq!(
            parse(&["join", "info", "db2", "192.0.2.22"]),
            Some(Command::Join(Joined::Info(vec![
                "db2".into(),
                "192.0.2.22".into()
            ])))
        );
        assert_eq!(
            parse(&["join", "done", "db2"]),
            Some(Command::Join(Joined::Done("db2".into())))
        );
        assert_eq!(parse(&["join", "info"]), None);
        assert_eq!(
            parse(&["node", "serve"]),
            Some(Command::Node(NodeCommand::Serve))
        );
        assert_eq!(
            parse(&["node", "status"]),
            Some(Command::Node(NodeCommand::Status))
        );
        assert_eq!(
            parse(&["node", "backup"]),
            Some(Command::Node(NodeCommand::Backup))
        );
        // The hub's key reaches a node only through `node serve`.
        assert_eq!(parse(&["node", "promote"]), None);
        assert_eq!(
            parse(&["db", "promote"]),
            Some(Command::Db(DbCommand::Promote))
        );
        assert_eq!(
            parse(&["db", "rejoin"]),
            Some(Command::Db(DbCommand::Rejoin))
        );
        assert_eq!(
            parse(&["db", "switchover"]),
            Some(Command::Db(DbCommand::Switchover))
        );
        assert_eq!(parse(&["db", "failover"]), None);
        assert_eq!(
            parse(&["db", "move", "db1", "db2", "--hub", "192.0.2.10"]),
            Some(Command::DbMove(DbMove::Begin {
                nodes: ["db1".into(), "db2".into()],
                hub: "192.0.2.10".into(),
                referee: None,
                referee_port: None,
            }))
        );
        assert_eq!(
            parse(&["db", "move", "--switch"]),
            Some(Command::DbMove(DbMove::Switch))
        );
        assert_eq!(
            parse(&["db", "move", "--retire"]),
            Some(Command::DbMove(DbMove::Retire))
        );
        assert_eq!(
            parse(&["db", "move", "--cancel"]),
            Some(Command::DbMove(DbMove::Cancel))
        );
        assert_eq!(parse(&["db", "move", "db1", "db2"]), None);
        assert_eq!(
            parse(&["disk", "push"]),
            Some(Command::DiskPush { off: false })
        );
        assert_eq!(
            parse(&["disk", "push", "off"]),
            Some(Command::DiskPush { off: true })
        );
        assert_eq!(parse(&["disk", "check"]), Some(Command::DiskCheck));
        assert_eq!(parse(&["disk", "push", "https://kuma.example.org/x"]), None);
        // A referee on another port: another PostgreSQL there holds 5432.
        let moving = |port: &str| {
            parse(&[
                "db",
                "move",
                "db1",
                "db2",
                "--hub",
                "192.0.2.10",
                "--referee",
                "ref",
                "--referee-port",
                port,
            ])
        };
        assert_eq!(
            moving("5433"),
            Some(Command::DbMove(DbMove::Begin {
                nodes: ["db1".into(), "db2".into()],
                hub: "192.0.2.10".into(),
                referee: Some("ref".into()),
                referee_port: Some(5433),
            }))
        );
        assert!(matches!(
            moving("5432"),
            Some(Command::DbMove(DbMove::Begin {
                referee_port: None,
                ..
            }))
        ));
        assert_eq!(moving("0"), None);
        assert_eq!(moving("65536"), None);
        assert_eq!(moving("five"), None);
        assert_eq!(
            parse(&[
                "db",
                "move",
                "db1",
                "db2",
                "--hub",
                "192.0.2.10",
                "--referee",
                "ref"
            ]),
            Some(Command::DbMove(DbMove::Begin {
                nodes: ["db1".into(), "db2".into()],
                hub: "192.0.2.10".into(),
                referee: Some("ref".into()),
                referee_port: None,
            }))
        );
    }

    #[test]
    fn update_checks_asks_or_goes_ahead() {
        assert_eq!(
            parse(&["update"]),
            Some(Command::Update {
                check: false,
                yes: false
            })
        );
        assert_eq!(
            parse(&["update", "--yes"]),
            Some(Command::Update {
                check: false,
                yes: true
            })
        );
        assert_eq!(
            parse(&["update", "--check"]),
            Some(Command::Update {
                check: true,
                yes: false
            })
        );
        assert_eq!(parse(&["update", "--check", "--yes"]), None);
        assert_eq!(parse(&["agent"]), Some(Command::Agent { install: false }));
        assert_eq!(
            parse(&["agent", "install"]),
            Some(Command::Agent { install: true })
        );
        assert_eq!(parse(&["agent", "now"]), None);
        assert_eq!(
            parse(&["archive", "move", "/srv/shared"]),
            Some(Command::ArchiveMove {
                new: std::path::PathBuf::from("/srv/shared"),
                switch: false
            })
        );
        assert_eq!(
            parse(&["archive", "move", "/srv/shared", "--switch"]),
            Some(Command::ArchiveMove {
                new: std::path::PathBuf::from("/srv/shared"),
                switch: true
            })
        );
        assert_eq!(parse(&["archive", "move"]), None);
        assert_eq!(parse(&["update", "now"]), None);
    }

    #[test]
    fn uninstall_names_each_part_to_remove_once() {
        use scannerpulse::setup::uninstall::Remove;
        assert_eq!(
            parse(&["uninstall"]),
            Some(Command::Uninstall(Remove::default()))
        );
        assert_eq!(
            parse(&["uninstall", "--remove-archive", "--remove-database"]),
            Some(Command::Uninstall(Remove {
                database: true,
                backups: false,
                archive: true
            }))
        );
        assert_eq!(
            parse(&["uninstall", "--remove-backups", "--remove-backups"]),
            None
        );
        assert_eq!(parse(&["uninstall", "--everything"]), None);
    }

    #[test]
    fn cert_make_takes_its_two_files_and_one_name_or_more() {
        assert_eq!(
            parse(&[
                "cert",
                "make",
                "--cert",
                "c.pem",
                "--key",
                "k.pem",
                "radio.example",
                "192.0.2.10"
            ]),
            Some(Command::CertMake {
                cert: "c.pem".into(),
                key: "k.pem".into(),
                names: vec!["radio.example".into(), "192.0.2.10".into()],
            })
        );
        assert_eq!(
            parse(&["cert", "make", "--cert", "c.pem", "--key", "k.pem"]),
            None
        );
        assert_eq!(parse(&["cert", "make", "radio.example"]), None);
    }

    #[test]
    fn db_update_runs_with_or_without_quiet() {
        assert_eq!(
            parse(&["db-update"]),
            Some(Command::DbUpdate { quiet: false })
        );
        assert_eq!(
            parse(&["db-update", "--quiet"]),
            Some(Command::DbUpdate { quiet: true })
        );
    }

    #[test]
    fn version_and_help_stand_alone() {
        assert_eq!(parse(&["--version"]), Some(Command::Version));
        assert_eq!(parse(&["--help"]), Some(Command::Help));
    }

    #[test]
    fn ingest_and_lease_take_no_argument() {
        assert_eq!(parse(&["ingest"]), Some(Command::Ingest));
        assert_eq!(parse(&["ingest", "--now"]), None);
        assert_eq!(parse(&["lease"]), Some(Command::Lease));
        assert_eq!(parse(&["lease", "--quiet"]), None);
        assert_eq!(parse(&["web"]), Some(Command::Web));
        assert_eq!(parse(&["web", "--now"]), None);
    }

    #[test]
    fn read_takes_a_zone_and_one_file_or_more() {
        assert_eq!(
            parse(&["read", "--zone", "UTC", "a.mp3", "b.mp3"]),
            Some(Command::Read {
                zone: "UTC".to_string(),
                files: vec!["a.mp3".to_string(), "b.mp3".to_string()],
                end_named: false,
            })
        );
        assert_eq!(parse(&["read", "--zone", "UTC"]), None);
        assert_eq!(parse(&["read", "a.mp3"]), None);
        assert_eq!(
            parse(&["read", "--zone", "UTC", "--end-named", "a.mp3"]),
            Some(Command::Read {
                zone: "UTC".to_string(),
                files: vec!["a.mp3".to_string()],
                end_named: true,
            })
        );
        assert_eq!(parse(&["read", "--zone", "UTC", "--end-named"]), None);
    }

    #[test]
    fn transcribe_takes_a_talkgroup_two_days_and_maybe_yes() {
        let args = [
            "transcribe",
            "--talkgroup",
            "SYSA/127",
            "--from",
            "2031-01-01",
            "--to",
            "2031-01-31",
        ];
        let want = |yes| Command::Transcribe {
            talkgroup: "SYSA/127".to_string(),
            from: "2031-01-01".to_string(),
            to: "2031-01-31".to_string(),
            yes,
        };
        assert_eq!(parse(&args), Some(want(false)));
        let mut with_yes = args.to_vec();
        with_yes.push("--yes");
        assert_eq!(parse(&with_yes), Some(want(true)));
        with_yes.push("--yes");
        assert_eq!(parse(&with_yes), None);
        assert_eq!(parse(&args[..5]), None);
    }

    #[test]
    fn asr_sample_takes_its_flags_in_any_order() {
        let want = |min: Option<&str>, seed: Option<&str>, yes| {
            Some(Command::Asr(Asr::Sample {
                set: "s1".into(),
                talkgroups: "list.txt".into(),
                calls: "400".into(),
                days: "180".into(),
                min_seconds: min.map(str::to_string),
                seed: seed.map(str::to_string),
                yes,
            }))
        };
        let base = [
            "asr",
            "sample",
            "--set",
            "s1",
            "--talkgroups",
            "list.txt",
            "--calls",
            "400",
            "--days",
            "180",
        ];
        assert_eq!(parse(&base), want(None, None, false));
        let mut all = base.to_vec();
        all.extend(["--yes", "--seed", "7", "--min-seconds", "5"]);
        assert_eq!(parse(&all), want(Some("5"), Some("7"), true));
        let reordered = [
            "asr",
            "sample",
            "--days",
            "180",
            "--calls",
            "400",
            "--talkgroups",
            "list.txt",
            "--set",
            "s1",
        ];
        assert_eq!(parse(&reordered), want(None, None, false));
        // A missing, repeated or unknown flag, or a flag without its value.
        assert_eq!(parse(&base[..8]), None);
        let mut twice = base.to_vec();
        twice.extend(["--set", "s2"]);
        assert_eq!(parse(&twice), None);
        let mut unknown = base.to_vec();
        unknown.push("--all");
        assert_eq!(parse(&unknown), None);
        let mut dangling = base.to_vec();
        dangling.push("--seed");
        assert_eq!(parse(&dangling), None);
        let mut flag_as_value = base.to_vec();
        flag_as_value.extend(["--seed", "--yes"]);
        assert_eq!(parse(&flag_as_value), None);
    }

    #[test]
    fn asr_todo_report_and_run_take_a_set() {
        assert_eq!(
            parse(&["asr", "todo", "--set", "s1"]),
            Some(Command::Asr(Asr::Todo { set: "s1".into() }))
        );
        assert_eq!(
            parse(&["asr", "report", "--set", "s1"]),
            Some(Command::Asr(Asr::Report { set: "s1".into() }))
        );
        assert_eq!(parse(&["asr", "report"]), None);
        assert_eq!(
            parse(&[
                "asr",
                "run",
                "--set",
                "s1",
                "--server",
                "http://asr-1/v1/audio/transcriptions",
                "--model",
                "model-y",
                "--prompt-file",
                "p.txt",
            ]),
            Some(Command::Asr(Asr::Run {
                set: "s1".into(),
                server: "http://asr-1/v1/audio/transcriptions".into(),
                model: "model-y".into(),
                prompt_file: Some("p.txt".into()),
                api: None,
                locale: None,
            }))
        );
        assert_eq!(parse(&["asr", "run", "--set", "s1", "--model", "m"]), None);
        assert_eq!(parse(&["asr"]), None);
        assert_eq!(parse(&["asr", "draw", "--set", "s1"]), None);
    }

    #[test]
    fn a_talkgroup_list_skips_comments_and_repeats_and_refuses_a_bad_line() {
        let list = talkgroup_list("# dispatch\nSYSA/127\n\n  SYSB/9 \nSYSA/127\n").unwrap();
        assert_eq!(
            list,
            vec![("SYSA".to_string(), 127), ("SYSB".to_string(), 9)]
        );
        let bad = talkgroup_list("SYSA/127\nAlpha Fire\n").unwrap_err();
        assert!(bad.contains("line 2"), "{bad}");
        assert!(talkgroup_list("# nothing\n").is_err());
    }

    #[test]
    fn ratings_report_takes_a_day() {
        assert_eq!(
            parse(&["ratings", "report"]),
            Some(Command::Ratings { since: None })
        );
        assert_eq!(
            parse(&["ratings", "report", "--since", "2026-10-30"]),
            Some(Command::Ratings {
                since: chrono::NaiveDate::from_ymd_opt(2026, 10, 30)
            })
        );
        assert_eq!(parse(&["ratings", "report", "--since", "today"]), None);
        assert_eq!(parse(&["ratings"]), None);
    }

    #[test]
    fn audit_takes_a_day_an_admin_and_follow() {
        assert_eq!(
            parse(&["audit"]),
            Some(Command::Audit {
                since: None,
                admin: None,
                follow: false
            })
        );
        assert_eq!(
            parse(&[
                "audit",
                "--since",
                "2026-10-23",
                "--admin",
                "ann",
                "--follow"
            ]),
            Some(Command::Audit {
                since: chrono::NaiveDate::from_ymd_opt(2026, 10, 23),
                admin: Some("ann".into()),
                follow: true
            })
        );
        assert_eq!(parse(&["audit", "--since", "yesterday"]), None);
        assert_eq!(parse(&["audit", "--admin"]), None);
    }

    #[test]
    fn a_command_is_recorded_only_when_it_changes_something() {
        for args in [
            &["settings", "set", "web.system_order", "[\"B\"]"][..],
            &["admin", "allow", "cy", "move"],
            &[
                "storage",
                "move",
                "2026-01-01",
                "2026-01-31",
                "Shelf",
                "--confirm",
                "move",
            ],
            &["jobs", "stop", "7"],
            &["rescan"],
            &["db", "switchover"],
            &["update", "--yes"],
            &["streets", "import", "a.dbf"],
            &["streets", "remove"],
        ] {
            let command = parse(args).unwrap_or_else(|| panic!("{args:?}"));
            assert!(changes_something(&command), "{args:?}");
        }
        for args in [
            &["settings", "list"][..],
            &["admin", "list"],
            &["talkgroups", "uncorrected"],
            &["jobs", "list"],
            &["status"],
            &["audit", "--follow"],
            &["update", "--check"],
            &["streets"],
        ] {
            let command = parse(args).unwrap_or_else(|| panic!("{args:?}"));
            assert!(!changes_something(&command), "{args:?}");
        }
    }

    #[test]
    fn a_command_that_asks_first_is_recorded_once_it_goes_ahead() {
        // Asked to type a name or a word: it succeeds only once it was typed,
        // and the change is made.
        for args in [
            &["talkgroup", "purge", "SYSB/31"][..],
            &["storage", "move", "2026-01-01", "2026-01-31", "Shelf"],
            &["storage", "purge-before", "2025-01-01"],
            &["staging", "discard", "SYSB"],
        ] {
            let command = parse(args).unwrap_or_else(|| panic!("{args:?}"));
            assert!(changes_something(&command), "{args:?}");
        }
        // Asked yes or no: a yes lets it go ahead.
        assert!(!answered_yes("n\n"));
        assert!(!WENT_AHEAD.load(Ordering::Relaxed));
        assert!(answered_yes("Y\n"));
        assert!(WENT_AHEAD.load(Ordering::Relaxed));
    }

    #[test]
    fn the_first_setup_is_not_recorded_the_commands_it_ran_are() {
        let setup = parse(&["setup"]).unwrap();
        assert!(!records(&setup, false));
        assert!(records(&setup, true));
        let set = parse(&["settings", "set", "web.system_order", "[\"B\"]"]).unwrap();
        assert!(records(&set, false));
        // The disk heartbeat on a database machine or the referee: no
        // database there to record it in.
        let disk = parse(&["disk", "push"]).unwrap();
        assert!(!records(&disk, false));
        assert!(records(&disk, true));
        assert!(!records(&parse(&["disk", "check"]).unwrap(), true));
        // A database machine's own push address: none either.
        let push = parse(&["backups", "push", "dump"]).unwrap();
        assert!(!records(&push, false));
        assert!(records(&push, true));
    }

    #[test]
    fn the_word_to_type_stands_out_only_in_color() {
        assert_eq!(highlighted("identify", false), "identify");
        assert_eq!(
            highlighted("identify", true),
            "\u{1b}[1;33midentify\u{1b}[0m"
        );
    }

    #[test]
    fn the_street_list_is_shown_imported_and_removed() {
        assert_eq!(parse(&["streets"]), Some(Command::Streets(Streets::Show)));
        assert_eq!(
            parse(&["streets", "import", "a.dbf", "b.dbf"]),
            Some(Command::Streets(Streets::Import(vec![
                "a.dbf".into(),
                "b.dbf".into()
            ])))
        );
        assert_eq!(
            parse(&["streets", "remove"]),
            Some(Command::Streets(Streets::Remove))
        );
        assert_eq!(parse(&["streets", "import"]), None);
        assert_eq!(parse(&["streets", "remove", "a.dbf"]), None);
    }

    #[test]
    fn a_recorded_command_reads_as_typed() {
        assert_eq!(
            as_typed(&["settings", "set", "web.system_order", "[\"B\", \"A\"]"]),
            "settings set web.system_order '[\"B\", \"A\"]'"
        );
        assert_eq!(
            as_typed(&["recorder", "add", "it's"]),
            "recorder add 'it'\\''s'"
        );
    }

    #[test]
    fn admin_takes_a_name_or_a_switch() {
        assert_eq!(
            parse(&["admin", "add", "ann"]),
            Some(Command::Admin(Admin::Add("ann".into(), Role::Super)))
        );
        assert_eq!(
            parse(&["admin", "add", "ann", "--associate"]),
            Some(Command::Admin(Admin::Add("ann".into(), Role::Associate)))
        );
        assert_eq!(
            parse(&["admin", "role", "ann", "super"]),
            Some(Command::Admin(Admin::Role("ann".into(), Role::Super)))
        );
        assert_eq!(parse(&["admin", "role", "ann", "boss"]), None);
        assert_eq!(
            parse(&["admin", "allow", "ann", "move", "purge"]),
            Some(Command::Admin(Admin::Switch(
                "ann".into(),
                vec!["move".into(), "purge".into()],
                true
            )))
        );
        assert_eq!(
            parse(&["admin", "deny", "ann", "move"]),
            Some(Command::Admin(Admin::Switch(
                "ann".into(),
                vec!["move".into()],
                false
            )))
        );
        assert_eq!(parse(&["admin", "allow", "ann"]), None);
        assert_eq!(
            parse(&["admin", "password-signin", "off"]),
            Some(Command::Admin(Admin::PasswordSignin(false)))
        );
        assert_eq!(parse(&["admin", "list"]), Some(Command::Admin(Admin::List)));
        assert_eq!(parse(&["admin", "add"]), None);
        assert_eq!(parse(&["admin", "add", "ann", "bob"]), None);
        assert_eq!(parse(&["admin", "password-signin", "yes"]), None);
        assert_eq!(parse(&["admin", "remove", "ann"]), None);
    }

    #[test]
    fn settings_take_a_key_and_a_value() {
        assert_eq!(
            parse(&["settings", "list"]),
            Some(Command::Settings(Settings::List))
        );
        assert_eq!(
            parse(&["settings", "set", "time_zone", "\"UTC\""]),
            Some(Command::Settings(Settings::Set(
                "time_zone".into(),
                "\"UTC\"".into()
            )))
        );
        assert_eq!(
            parse(&["settings", "unset", "time_zone"]),
            Some(Command::Settings(Settings::Unset("time_zone".into())))
        );
        assert_eq!(parse(&["settings", "set", "time_zone"]), None);
        assert_eq!(parse(&["settings"]), None);
    }

    #[test]
    fn favorites_take_a_name_and_talkgroups() {
        assert_eq!(
            parse(&["favorites", "set", "Fire", "SYSA/1", "SYSA/2"]),
            Some(Command::Favorites(Favorites::Set(
                "Fire".into(),
                vec!["SYSA/1".into(), "SYSA/2".into()]
            )))
        );
        assert_eq!(parse(&["favorites", "set", "Fire"]), None);
        assert_eq!(
            parse(&["favorites", "remove", "Fire"]),
            Some(Command::Favorites(Favorites::Remove("Fire".into())))
        );
        assert_eq!(parse(&["viewers"]), Some(Command::Viewers));
        assert_eq!(
            parse(&["storage", "list"]),
            Some(Command::Storage(StorageCommand::List))
        );
        assert_eq!(
            parse(&["storage", "add", "Cold 2024", "/srv/cold"]),
            Some(Command::Storage(StorageCommand::Add {
                name: "Cold 2024".into(),
                folder: PathBuf::from("/srv/cold"),
            }))
        );
        assert_eq!(
            parse(&["storage", "remove", "Cold 2024"]),
            Some(Command::Storage(StorageCommand::Remove {
                name: "Cold 2024".into()
            }))
        );
        assert_eq!(
            parse(&[
                "storage",
                "move",
                "2025-01-01",
                "2025-06-30",
                "Cold 2024",
                "--confirm",
                "move"
            ]),
            Some(Command::Storage(StorageCommand::Move {
                from: "2025-01-01".parse().unwrap(),
                until: "2025-06-30".parse().unwrap(),
                to: "Cold 2024".into(),
                confirm: Some("move".into()),
            }))
        );
        assert_eq!(
            parse(&["storage", "move", "2025-01-01", "June", "Cold"]),
            None
        );
        assert_eq!(
            parse(&[
                "storage",
                "purge-before",
                "2025-01-01",
                "--confirm",
                "2025-01-01"
            ]),
            Some(Command::Storage(StorageCommand::PurgeBefore {
                before: "2025-01-01".parse().unwrap(),
                confirm: Some("2025-01-01".into()),
            }))
        );
        assert_eq!(parse(&["storage", "purge-before", "January"]), None);
        assert_eq!(
            parse(&["storage", "import", "Old", "/srv/old", "--review"]),
            Some(Command::Storage(StorageCommand::Import {
                name: "Old".into(),
                folder: PathBuf::from("/srv/old"),
                review: true,
                offset: None,
                name_time: None,
            }))
        );
        assert_eq!(
            parse(&["storage", "import", "Old", "/srv/old", "--offset", "-01:00"]),
            Some(Command::Storage(StorageCommand::Import {
                name: "Old".into(),
                folder: PathBuf::from("/srv/old"),
                review: false,
                offset: Some(-60),
                name_time: None,
            }))
        );
        assert_eq!(
            parse(&["storage", "import", "Old", "/srv/old", "--names", "end"]),
            Some(Command::Storage(StorageCommand::Import {
                name: "Old".into(),
                folder: PathBuf::from("/srv/old"),
                review: false,
                offset: None,
                name_time: Some(scannerpulse::reader::NameTime::End),
            }))
        );
        assert_eq!(
            parse(&["storage", "import", "Old", "/srv/old", "--names", "middle"]),
            None
        );
        assert_eq!(
            parse(&["storage", "import", "Old", "/srv/old", "--offset", "1h"]),
            None
        );
        assert_eq!(
            parse(&[
                "storage", "import", "Old", "/srv/old", "--review", "--offset", "+01:00"
            ]),
            None
        );
        assert_eq!(
            parse(&["storage", "consolidate", "Old", "--confirm", "move"]),
            Some(Command::Storage(StorageCommand::Consolidate {
                name: "Old".into(),
                confirm: Some("move".into()),
            }))
        );
        assert_eq!(
            parse(&["recorder", "list"]),
            Some(Command::Recorder(RecorderCommand::List))
        );
        assert_eq!(
            parse(&["recorder", "add", "east", "/srv/in/east"]),
            Some(Command::Recorder(RecorderCommand::Add {
                name: "east".into(),
                folder: "/srv/in/east".into(),
                asked: false
            }))
        );
        assert_eq!(
            parse(&["recorder", "add", "east", "/srv/in/east", "--when-asked"]),
            Some(Command::Recorder(RecorderCommand::Add {
                name: "east".into(),
                folder: "/srv/in/east".into(),
                asked: true
            }))
        );
        assert_eq!(
            parse(&["recorder", "bring-in", "east"]),
            Some(Command::Recorder(RecorderCommand::Change {
                change: recorders::Change::BringIn,
                name: "east".into()
            }))
        );
        assert_eq!(parse(&["recorder", "add", "east"]), None);
        assert_eq!(parse(&["recorder", "delete", "east"]), None);
        assert_eq!(
            parse(&["recorder", "add", "east", "/srv/in/east", "--asked"]),
            None
        );
        assert_eq!(parse(&["viewers", "all"]), None);
    }

    #[test]
    fn names_staging_and_the_preview_take_their_words() {
        assert_eq!(
            parse(&["recorder", "preview", "east"]),
            Some(Command::Recorder(RecorderCommand::Preview {
                name: "east".into()
            }))
        );
        assert_eq!(
            parse(&["names", "list"]),
            Some(Command::Waiting(Waiting::Names))
        );
        assert_eq!(
            parse(&["names", "approve", "SYSA/7", "Group Seven"]),
            Some(Command::Waiting(Waiting::Approve {
                talkgroup: "SYSA/7".into(),
                name: "Group Seven".into()
            }))
        );
        assert_eq!(
            parse(&["names", "dismiss", "SYSA/7", "Grp 7"]),
            Some(Command::Waiting(Waiting::Dismiss {
                talkgroup: "SYSA/7".into(),
                name: "Grp 7".into()
            }))
        );
        assert_eq!(parse(&["names", "approve", "SYSA/7"]), None);
        assert_eq!(
            parse(&["staging", "list"]),
            Some(Command::Waiting(Waiting::Staging))
        );
        assert_eq!(
            parse(&["staging", "new-system", "SYSB"]),
            Some(Command::Waiting(Waiting::NewSystem {
                system: "SYSB".into()
            }))
        );
        assert_eq!(
            parse(&["staging", "map", "SYSB", "SYSA"]),
            Some(Command::Waiting(Waiting::Map {
                system: "SYSB".into(),
                to: "SYSA".into()
            }))
        );
        assert_eq!(
            parse(&["staging", "discard", "SYSB"]),
            Some(Command::Waiting(Waiting::Discard {
                system: "SYSB".into(),
                confirm: None
            }))
        );
        assert_eq!(
            parse(&["staging", "discard", "SYSB", "--confirm", "SYSB"]),
            Some(Command::Waiting(Waiting::Discard {
                system: "SYSB".into(),
                confirm: Some("SYSB".into())
            }))
        );
        assert_eq!(parse(&["staging", "map", "SYSB"]), None);
    }

    #[test]
    fn jobs_take_an_id_or_their_flags() {
        assert_eq!(parse(&["jobs", "list"]), Some(Command::Jobs(Jobs::List)));
        assert_eq!(
            parse(&["jobs", "stop", "7"]),
            Some(Command::Jobs(Jobs::Stop(7)))
        );
        assert_eq!(parse(&["jobs", "stop", "seven"]), None);
        assert_eq!(
            parse(&["jobs", "queue", "--yes"]),
            Some(Command::Jobs(Jobs::Queue {
                talkgroup: None,
                from: None,
                to: None,
                again: false,
                yes: true
            }))
        );
        assert_eq!(
            parse(&[
                "jobs",
                "queue",
                "--talkgroup",
                "SYSA/7",
                "--from",
                "2031-01-01"
            ]),
            Some(Command::Jobs(Jobs::Queue {
                talkgroup: Some("SYSA/7".into()),
                from: Some("2031-01-01".into()),
                to: None,
                again: false,
                yes: false
            }))
        );
        assert_eq!(
            parse(&["jobs", "asr-run", "--set", "s1", "--server", "u"]),
            None
        );
        assert_eq!(parse(&["jobs", "queue", "--day", "x"]), None);
        assert!(matches!(
            parse(&["jobs", "queue", "--again"]),
            Some(Command::Jobs(Jobs::Queue { again: true, .. }))
        ));
    }

    #[test]
    fn the_transcription_commands_take_a_talkgroup_and_a_switch() {
        assert_eq!(
            parse(&["talkgroup", "transcribe", "SYSA/7", "on"]),
            Some(Command::TalkgroupSwitch {
                switch: talkgroups::Switch::Transcribe,
                talkgroup: "SYSA/7".into(),
                on: true
            })
        );
        assert_eq!(
            parse(&["talkgroup", "streets", "SYSA/7", "off"]),
            Some(Command::TalkgroupSwitch {
                switch: talkgroups::Switch::Streets,
                talkgroup: "SYSA/7".into(),
                on: false
            })
        );
        assert_eq!(parse(&["talkgroup", "transcribe", "SYSA/7", "yes"]), None);
        assert_eq!(parse(&["talkgroup", "streets", "SYSA/7"]), None);
        assert_eq!(
            parse(&["queue", "retry-failed"]),
            Some(Command::RetryFailed)
        );
        assert_eq!(parse(&["asr", "sets"]), Some(Command::Asr(Asr::Sets)));
    }

    #[test]
    fn the_data_commands_are_read() {
        assert_eq!(
            parse(&["talkgroup", "rename", "SYSA/7", "Alpha / Fire"]),
            Some(Command::TalkgroupRename {
                talkgroup: "SYSA/7".into(),
                name: "Alpha / Fire".into()
            })
        );
        assert_eq!(parse(&["talkgroup", "rename", "SYSA/7"]), None);
        assert_eq!(
            parse(&["talkgroup", "correct", "SYSA/7", "--confirm", "Alpha"]),
            Some(Command::Data(Data::Correct {
                talkgroup: "SYSA/7".into(),
                confirm: Some("Alpha".into())
            }))
        );
        assert_eq!(
            parse(&["talkgroup", "correct", "SYSA/7"]),
            Some(Command::Data(Data::Correct {
                talkgroup: "SYSA/7".into(),
                confirm: None
            }))
        );
        assert_eq!(parse(&["talkgroup", "correct", "SYSA/7", "--yes"]), None);
        assert_eq!(
            parse(&["talkgroup", "merge", "SYSA/7", "--into", "SYSA/8"]),
            Some(Command::Data(Data::Merge {
                talkgroup: "SYSA/7".into(),
                into: "SYSA/8".into(),
                confirm: None
            }))
        );
        assert_eq!(parse(&["talkgroup", "merge", "SYSA/7"]), None);
        assert_eq!(
            parse(&["talkgroup", "purge", "SYSA/7", "--confirm", "Group 7"]),
            Some(Command::Data(Data::Purge {
                talkgroup: "SYSA/7".into(),
                confirm: Some("Group 7".into())
            }))
        );
        assert_eq!(
            parse(&["talkgroups", "uncorrected"]),
            Some(Command::Uncorrected)
        );
        assert_eq!(
            parse(&["talkgroups", "identify", "--confirm", "identify"]),
            Some(Command::Data(Data::Identify {
                confirm: Some("identify".into())
            }))
        );
        assert_eq!(
            parse(&["talkgroups", "identify"]),
            Some(Command::Data(Data::Identify { confirm: None }))
        );
        assert_eq!(parse(&["talkgroups", "identify", "--yes"]), None);
    }

    #[test]
    fn calls_retime_parses() {
        let retime = |names_end, undo, confirm: Option<&str>| {
            Some(Command::Data(Data::Retime {
                recorder: "live".into(),
                days: None,
                names_end,
                undo,
                confirm: confirm.map(Into::into),
            }))
        };
        assert_eq!(
            parse(&["calls", "retime", "live", "--names", "end"]),
            retime(true, false, None)
        );
        assert_eq!(
            parse(&[
                "calls",
                "retime",
                "live",
                "--names",
                "end",
                "--confirm",
                "retime"
            ]),
            retime(true, false, Some("retime"))
        );
        assert_eq!(
            parse(&["calls", "retime", "live", "--undo"]),
            retime(false, true, None)
        );
        assert_eq!(
            parse(&["calls", "retime", "live", "--undo", "--names", "end"]),
            None
        );
        assert_eq!(
            parse(&["calls", "retime", "live", "--names", "start"]),
            None
        );
        assert_eq!(parse(&["calls", "retime"]), None);
        let day = |d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").unwrap();
        let ranged = [
            "calls",
            "retime",
            "live",
            "--names",
            "end",
            "--from",
            "2026-11-01",
            "--until",
            "2026-11-22",
        ];
        assert_eq!(
            parse(&ranged),
            Some(Command::Data(Data::Retime {
                recorder: "live".into(),
                days: Some((day("2026-11-01"), day("2026-11-22"))),
                names_end: true,
                undo: false,
                confirm: None,
            }))
        );
        // both ends or neither; real dates; not with --undo
        assert_eq!(parse(&ranged[..7]), None);
        assert_eq!(
            parse(&[
                "calls",
                "retime",
                "live",
                "--names",
                "end",
                "--until",
                "2026-11-22"
            ]),
            None
        );
        assert_eq!(
            parse(&[
                "calls",
                "retime",
                "live",
                "--names",
                "end",
                "--from",
                "2026-11-31",
                "--until",
                "2026-12-01"
            ]),
            None
        );
        assert_eq!(
            parse(&[
                "calls",
                "retime",
                "live",
                "--undo",
                "--from",
                "2026-11-01",
                "--until",
                "2026-11-22"
            ]),
            None
        );
    }

    #[test]
    fn anything_else_is_refused() {
        let refused: [&[&str]; 9] = [
            &[],
            &["nonsense"],
            &["db-update", "--quite"],
            &["db-update", "--help"],
            &["db-update", "--quiet", "--quiet"],
            &["db-update", "extra"],
            &["--quiet"],
            &["--version", "db-update"],
            &["--help", "--version"],
        ];
        for args in refused {
            assert_eq!(parse(args), None, "{args:?}");
        }
    }
}
