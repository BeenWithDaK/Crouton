use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use crouton_license::Tier;
use crouton_license_signer::{
    Error, SignOptions, keygen, now_unix, parse_expires_at, pubkey_literal, sign, verify_license,
};

#[derive(Parser)]
#[command(
    name = "crouton-license-signer",
    about = "Offline Ed25519 license signer for Crouton"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate an Ed25519 key pair.
    Keygen {
        /// Directory for the key files.
        #[arg(long)]
        out_dir: PathBuf,
        /// Key id embedded in both files.
        #[arg(long, default_value = "k1")]
        key_id: String,
        /// Allow writing inside a git work tree.
        #[arg(long)]
        force_in_repo: bool,
    },
    /// Issue a signed license.
    Sign {
        /// Private key file. May also come from CROUTON_SIGNING_KEY_FILE.
        #[arg(long, env = "CROUTON_SIGNING_KEY_FILE")]
        key: PathBuf,
        /// Purchased edition.
        #[arg(long)]
        tier: TierArg,
        /// Name the license is issued to.
        #[arg(long)]
        name: String,
        /// Contact address.
        #[arg(long)]
        email: Option<String>,
        /// License id; generated when absent.
        #[arg(long)]
        license_id: Option<String>,
        /// Expiry as Unix seconds or YYYY-MM-DD.
        #[arg(long)]
        expires_at: Option<String>,
        /// Machine cap.
        #[arg(long)]
        max_machines: Option<u64>,
        /// Agent cap.
        #[arg(long)]
        max_agents: Option<u64>,
        /// Message cap.
        #[arg(long)]
        max_messages: Option<u64>,
        /// Order reference.
        #[arg(long)]
        order_ref: Option<String>,
        /// Ledger CSV; defaults beside the private key.
        #[arg(long)]
        ledger: Option<PathBuf>,
        /// License file to write. Must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify a license file.
    Verify {
        /// License file to verify.
        file: PathBuf,
        /// Public key file, public key line, or base64 of the raw 32 bytes.
        #[arg(long)]
        pubkey: Option<String>,
    },
    /// Print a public key as a TRUSTED_KEYS literal.
    Pubkey {
        /// Private key file.
        #[arg(long)]
        key: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TierArg {
    Individual,
    Team,
}

impl From<TierArg> for Tier {
    fn from(value: TierArg) -> Self {
        match value {
            TierArg::Individual => Self::Individual,
            TierArg::Team => Self::Team,
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    match Cli::parse().command {
        Command::Keygen {
            out_dir,
            key_id,
            force_in_repo,
        } => {
            let generated = keygen(&out_dir, &key_id, force_in_repo)?;
            println!("wrote private key {}", generated.private_path.display());
            println!("wrote public key  {}", generated.public_path.display());
            Ok(())
        }
        Command::Sign {
            key,
            tier,
            name,
            email,
            license_id,
            expires_at,
            max_machines,
            max_agents,
            max_messages,
            order_ref,
            ledger,
            out,
        } => {
            let expires_at = expires_at.as_deref().map(parse_expires_at).transpose()?;
            let options = SignOptions {
                key_path: key,
                tier: tier.into(),
                name,
                email,
                license_id,
                expires_at,
                max_machines,
                max_agents,
                max_messages,
                order_ref,
                ledger_path: ledger,
                out_path: out,
            };
            let outcome = sign(&options, now_unix())?;
            println!(
                "issued license {} with key {}",
                outcome.license_id, outcome.key_id
            );
            println!("wrote {}", outcome.out_path.display());
            println!("appended {}", outcome.ledger_path.display());
            Ok(())
        }
        Command::Verify { file, pubkey } => {
            let text = std::fs::read_to_string(&file)
                .map_err(|error| Error::new(format!("cannot read {}: {error}", file.display())))?;
            let license = verify_license(&text, pubkey.as_deref(), now_unix())?;
            println!("license id:  {}", license.license_id());
            println!("key id:      {}", license.key_id());
            println!("tier:        {}", license.tier());
            println!("licensee:    {}", license.licensee_name());
            if let Some(email) = license.licensee_email() {
                println!("email:       {email}");
            }
            println!("issued at:   {}", license.issued_at());
            match license.expires_at() {
                Some(expires_at) => println!("expires at:  {expires_at}"),
                None => println!("expires at:  never"),
            }
            if let Some(order_ref) = license.order_ref() {
                println!("order ref:   {order_ref}");
            }
            println!("limits:      {}", license.effective_limits());
            println!("result:      valid");
            Ok(())
        }
        Command::Pubkey { key } => {
            print!("{}", pubkey_literal(&key)?);
            Ok(())
        }
    }
}
