use clap::{Args, Parser, Subcommand};
use crouton_config::{
    apply_pull, config_repo, git_status, machine_token, operator_token, pull_preview, push,
    store_machine_token, store_operator_token,
};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::io::{self, Write};

#[derive(Parser)]
#[command(name = "crouton", about = "Manage your Crouton agent fleet")]
struct Cli {
    #[arg(long, global = true, default_value = "http://127.0.0.1:7400")]
    server: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Machine {
        #[command(subcommand)]
        command: MachineCommand,
    },
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    Crumb {
        #[command(subcommand)]
        command: CrumbCommand,
    },
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    StoreOperatorToken,
}

#[derive(Subcommand)]
enum MachineCommand {
    Register {
        #[arg(long)]
        name: String,
        #[arg(long)]
        address: Option<String>,
        #[arg(long, env = "CROUTON_ENROLLMENT_TOKEN")]
        enrollment_token: String,
    },
    List,
    Heartbeat {
        #[arg(long)]
        machine_id: String,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    List,
    Start {
        #[arg(long)]
        machine_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        project_id: Option<String>,
        /// ACP runtime: cursor or grok-build (default: auto-detect)
        #[arg(long, value_parser = ["cursor", "grok-build"])]
        runtime: Option<String>,
        /// Custom ACP command line, e.g. "my-agent acp" (wins over --runtime)
        #[arg(long)]
        agent_command: Option<String>,
        #[arg(long)]
        directory: Option<String>,
    },
    Stop {
        #[arg(long)]
        machine_id: String,
        #[arg(long)]
        agent_id: String,
    },
    Restart {
        #[arg(long)]
        machine_id: String,
        #[arg(long)]
        agent_id: String,
        /// Switch runtime on restart: cursor or grok-build
        #[arg(long, value_parser = ["cursor", "grok-build"])]
        runtime: Option<String>,
        #[arg(long)]
        agent_command: Option<String>,
    },
    Prompt {
        #[arg(long)]
        machine_id: String,
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        prompt: String,
    },
    Output {
        #[arg(long)]
        machine_id: String,
        #[arg(long)]
        agent_id: String,
    },
    Pin {
        #[arg(long)]
        agent_id: String,
        #[arg(long)]
        pinned: bool,
    },
}

#[derive(Subcommand)]
enum ProjectCommand {
    List,
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "#7C8CF8")]
        accent_color: String,
        #[arg(long)]
        default_machine_id: Option<String>,
        #[arg(long)]
        default_directory: Option<String>,
    },
}

#[derive(Subcommand)]
enum CrumbCommand {
    Allow(NamePair),
    Revoke(NamePair),
    Send {
        #[arg(long)]
        machine_id: String,
        #[arg(long)]
        sender: String,
        #[arg(long)]
        recipient: String,
        #[arg(long)]
        thread_id: String,
        #[arg(long)]
        body: String,
        #[arg(long, default_value_t = false)]
        is_action: bool,
    },
    Human {
        #[arg(long)]
        recipient: String,
        #[arg(long)]
        thread_id: String,
        #[arg(long)]
        body: String,
    },
    Feed,
    Mentions,
    Approvals,
    Approve {
        #[arg(long)]
        approval_id: String,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        approved: bool,
    },
    Thread {
        #[arg(long)]
        thread_id: String,
    },
    Mute {
        #[arg(long)]
        thread_id: String,
        #[arg(long)]
        muted: bool,
    },
}

#[derive(Args)]
struct NamePair {
    #[arg(long)]
    sender: String,
    #[arg(long)]
    recipient: String,
}

#[derive(Subcommand)]
enum SyncCommand {
    Status,
    Pull,
    Push,
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("crouton: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())?;
    let base = cli.server.trim_end_matches('/');
    match cli.command {
        Command::Machine { command } => match command {
            MachineCommand::Register {
                name,
                address,
                enrollment_token,
            } => {
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/machines/register"),
                    Some(json!({
                        "name": name,
                        "address": address,
                        "enrollment_token": enrollment_token,
                    })),
                )
                .await?;
                let token = result
                    .get("machine_token")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "hub did not return a machine token".to_owned())?;
                let machine_id = result
                    .pointer("/machine/id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "hub response did not contain a machine id".to_owned())?;
                store_machine_token(machine_id, token)?;
                let mut safe_result = result;
                safe_result["machine_token"] = Value::Null;
                print_json(&safe_result);
            }
            MachineCommand::List => {
                print_json(&api(&client, Method::GET, &format!("{base}/api/machines"), None).await?)
            }
            MachineCommand::Heartbeat { machine_id } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/machines/{machine_id}/heartbeat"),
                    Some(json!({ "token": token })),
                )
                .await?;
                print_json(&result);
            }
        },
        Command::Agent { command } => match command {
            AgentCommand::List => {
                print_json(&api(&client, Method::GET, &format!("{base}/api/agents"), None).await?)
            }
            AgentCommand::Start {
                machine_id,
                name,
                project_id,
                runtime,
                agent_command,
                directory,
            } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/agents"),
                    Some(json!({
                        "machine_id": machine_id,
                        "machine_token": token,
                        "name": name,
                        "project_id": project_id,
                        "runtime": runtime,
                        "agent_command": agent_command,
                        "directory": directory,
                    })),
                )
                .await?;
                print_json(&result);
            }
            AgentCommand::Stop {
                machine_id,
                agent_id,
            } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/agents/{agent_id}/stop"),
                    Some(json!({ "machine_id": machine_id, "machine_token": token })),
                )
                .await?;
                print_json(&result);
            }
            AgentCommand::Restart {
                machine_id,
                agent_id,
                runtime,
                agent_command,
            } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/agents/{agent_id}/restart"),
                    Some(json!({ "machine_id": machine_id, "machine_token": token, "runtime": runtime, "agent_command": agent_command })),
                )
                .await?;
                print_json(&result);
            }
            AgentCommand::Prompt {
                machine_id,
                agent_id,
                prompt,
            } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/agents/{agent_id}/prompt"),
                    Some(json!({
                        "machine_id": machine_id,
                        "machine_token": token,
                        "prompt": prompt,
                    })),
                )
                .await?;
                match result.get("reply").and_then(Value::as_str) {
                    Some(reply) => println!("{reply}"),
                    None => print_json(&result),
                }
            }
            AgentCommand::Output {
                machine_id,
                agent_id,
            } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/agents/{agent_id}/output"),
                    Some(json!({
                        "machine_id": machine_id,
                        "machine_token": token,
                    })),
                )
                .await?;
                print_json(&result);
            }
            AgentCommand::Pin { agent_id, pinned } => {
                let result = api(
                    &client,
                    Method::PUT,
                    &format!("{base}/api/agents/{agent_id}/pin"),
                    Some(json!({ "pinned": pinned })),
                )
                .await?;
                print_json(&result);
            }
        },
        Command::Project { command } => match command {
            ProjectCommand::List => {
                print_json(&api(&client, Method::GET, &format!("{base}/api/projects"), None).await?)
            }
            ProjectCommand::Create {
                name,
                accent_color,
                default_machine_id,
                default_directory,
            } => {
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/projects"),
                    Some(json!({ "name": name, "accent_color": accent_color, "default_machine_id": default_machine_id, "default_directory": default_directory })),
                )
                .await?;
                print_json(&result);
            }
        },
        Command::Crumb { command } => match command {
            CrumbCommand::Allow(pair) => {
                api(
                    &client,
                    Method::PUT,
                    &format!("{base}/api/permissions"),
                    Some(json!({ "sender": pair.sender, "recipient": pair.recipient, "allowed": true })),
                )
                .await?;
                println!("permission updated");
            }
            CrumbCommand::Revoke(pair) => {
                api(
                    &client,
                    Method::PUT,
                    &format!("{base}/api/permissions"),
                    Some(json!({ "sender": pair.sender, "recipient": pair.recipient, "allowed": false })),
                )
                .await?;
                println!("permission updated");
            }
            CrumbCommand::Send {
                machine_id,
                sender,
                recipient,
                thread_id,
                body,
                is_action,
            } => {
                let token = machine_token(&machine_id)?;
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/crumbs/send"),
                    Some(json!({ "machine_id": machine_id, "machine_token": token, "sender": sender, "recipient": recipient, "thread_id": thread_id, "body": body, "is_action": is_action })),
                )
                .await?;
                print_json(&result);
                // A blocked Crumb is a failure, not a success with a
                // funny string: say why and exit nonzero.
                if let Some(message) = send_failure(&result, &sender, &recipient) {
                    return Err(message);
                }
            }
            CrumbCommand::Human {
                recipient,
                thread_id,
                body,
            } => {
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/crumbs/human"),
                    Some(json!({ "recipient": recipient, "thread_id": thread_id, "body": body })),
                )
                .await?;
                print_json(&result);
            }
            CrumbCommand::Feed => {
                print_json(
                    &api(
                        &client,
                        Method::GET,
                        &format!("{base}/api/crumbs/feed"),
                        None,
                    )
                    .await?,
                );
            }
            CrumbCommand::Mentions => {
                print_json(
                    &api(
                        &client,
                        Method::GET,
                        &format!("{base}/api/crumbs/mentions"),
                        None,
                    )
                    .await?,
                );
            }
            CrumbCommand::Approvals => {
                print_json(
                    &api(
                        &client,
                        Method::GET,
                        &format!("{base}/api/crumbs/approvals"),
                        None,
                    )
                    .await?,
                );
            }
            CrumbCommand::Approve {
                approval_id,
                approved,
            } => {
                let result = api(
                    &client,
                    Method::POST,
                    &format!("{base}/api/crumbs/approvals/{approval_id}"),
                    Some(json!({ "approved": approved })),
                )
                .await?;
                print_json(&result);
            }
            CrumbCommand::Thread { thread_id } => {
                print_json(
                    &api(
                        &client,
                        Method::GET,
                        &format!("{base}/api/crumbs/threads/{thread_id}"),
                        None,
                    )
                    .await?,
                );
            }
            CrumbCommand::Mute { thread_id, muted } => {
                api(
                    &client,
                    Method::PUT,
                    &format!("{base}/api/crumbs/threads/{thread_id}/mute"),
                    Some(json!({ "muted": muted })),
                )
                .await?;
                println!("thread mute state updated");
            }
        },
        Command::Sync { command } => sync(command)?,
        Command::Auth { command } => match command {
            AuthCommand::StoreOperatorToken => {
                let token = std::env::var("CROUTON_OPERATOR_TOKEN")
                    .map_err(|_| "set CROUTON_OPERATOR_TOKEN before storing it".to_owned())?;
                store_operator_token(&token)?;
                println!("Operator token stored in the platform credential store");
            }
        },
    }
    Ok(())
}

fn sync(command: SyncCommand) -> Result<(), String> {
    let repo = config_repo()?;
    match command {
        SyncCommand::Status => {
            let overlay = crouton_config::ensure_overlay(&repo)?;
            println!("Repository: {}", repo.display());
            println!("Overlay: {}", overlay.display());
            let status = git_status(&repo)?;
            if status.trim().is_empty() {
                println!("Working tree clean");
            } else {
                print!("{status}");
            }
        }
        SyncCommand::Pull => {
            let (upstream, diff) = pull_preview(&repo)?;
            if diff.trim().is_empty() {
                println!("Already up to date with {upstream}");
                return Ok(());
            }
            println!("{diff}");
            print!("Apply this fast-forward pull? [y/N] ");
            io::stdout().flush().map_err(|error| error.to_string())?;
            let mut answer = String::new();
            io::stdin()
                .read_line(&mut answer)
                .map_err(|error| error.to_string())?;
            if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                println!("Pull cancelled");
                return Ok(());
            }
            println!("{}", apply_pull(&repo, &upstream)?);
        }
        SyncCommand::Push => {
            push(&repo, "Sync agent config from this host")?;
            println!("Config changes pushed");
        }
    }
    Ok(())
}

async fn api(
    client: &Client,
    method: Method,
    url: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let mut request = client.request(method, url);
    if let Ok(token) = operator_token() {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        return Err(format!("hub returned {status}: {text}"));
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|error| format!("invalid hub response: {error}"))
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// Human explanation for a non-delivered Crumb, or None if it delivered
/// (or is waiting on approval, which is a normal outcome).
fn send_failure(result: &Value, sender: &str, recipient: &str) -> Option<String> {
    match result.as_str() {
        Some("NotReachable") => Some(format!(
            "Crumb not delivered: {sender} or {recipient} is not running.              Check `crouton agent list` - a stopped agent shows why it stopped."
        )),
        Some("PermissionDenied") => Some(format!(
            "Crumb blocked: {sender} is not allowed to message {recipient}.              Allow the pair first: crouton crumb allow --sender {sender} --recipient {recipient}"
        )),
        Some("UnknownSender") => Some(format!(
            "Crumb not delivered: no agent named {sender} is registered."
        )),
        _ => {
            if result.get("ThreadLimitReached").is_some() {
                Some("Crumb blocked: this thread hit its exchange limit.".to_owned())
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_sends_explain_themselves() {
        let message = send_failure(&json!("NotReachable"), "builder", "tester")
            .expect("NotReachable is a failure");
        assert!(message.contains("not running"), "{message}");
        let message = send_failure(&json!("PermissionDenied"), "builder", "tester")
            .expect("PermissionDenied is a failure");
        assert!(message.contains("crumb allow"), "{message}");
        assert!(send_failure(&json!({"Delivered": {}}), "a", "b").is_none());
        assert!(send_failure(&json!({"ApprovalRequired": {}}), "a", "b").is_none());
    }
}
