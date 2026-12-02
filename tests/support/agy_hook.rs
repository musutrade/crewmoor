use crewmoor::{
    Result,
    feedback::INSTANCE_ENV,
    message::{Config, Native, Transport},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

pub struct HookTransport<'a> {
    pub instance: &'a str,
    pub conversation: &'a str,
    pub reply: RefCell<Option<Value>>,
    pub ticket: RefCell<Option<String>>,
}
impl<'a> HookTransport<'a> {
    pub fn new(instance: &'a str, conversation: &'a str) -> Self {
        Self {
            instance,
            conversation,
            reply: RefCell::new(None),
            ticket: RefCell::new(None),
        }
    }
}
impl Transport for HookTransport<'_> {
    fn call(&self, config: &Config, args: &[String]) -> Result<Value> {
        let result = Native.call(config, args)?;
        let ticket = match args {
            [agent, prompt, _, ticket] if agent == "agent" && prompt == "prompt" => ticket,
            [send, _, ticket, ..] if send == "send" => ticket,
            _ => return Ok(result),
        };
        assert!(ticket.starts_with("CM-"));
        let reply = callback(
            &config.feedback_registry,
            self.instance,
            self.conversation,
            ticket,
        );
        self.ticket.replace(Some(ticket.clone()));
        self.reply.replace(Some(reply));
        Ok(result)
    }
}

pub fn callback(registry: &Path, instance: &str, conversation: &str, prompt: &str) -> Value {
    let mut process = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "hook", "antigravity"])
        .arg(registry)
        .arg("--deliver")
        .env(INSTANCE_ENV, instance)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({"hookEventName":"PreInvocation", "lastUserInput":prompt, "conversationId":conversation});
    process
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}
