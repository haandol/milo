//! The scripts of the fixture repository and of the evaluator's probe writers. Bun runs them inside the isolation, where
//! they check what the gate cannot see from outside it.

use cruntime::TOOL_VERSION;
use jsjson::{Object, arr, obj, stringify_string};

/// The port the fixture's web app listens on.
pub const UI_PORT: u16 = 4100;

/// The one test account of the UI test lane, which the seed creates. Its values are fixture values, never a credential.
pub const UI_ACCOUNT: &str = "member";
pub const UI_USERNAME: &str = "member@example.test";
pub const UI_PASSWORD: &str = "fixture-pass-4100";

/// The probe the evaluator writes for the scenario without the UI test lane.
pub const PROBE_FILE: &str = ".milo-evaluation/answer.mjs";

/// The probe the evaluator writes for the scenario the screen shows.
pub const UI_PROBE_FILE: &str = ".milo-evaluation/order.mjs";

/// The UI test the evaluator writes beside its probe.
const UI_TEST_FILE: &str = ".milo-evaluation/ui/login.json";

/// What a probe writer prints once it wrote its files.
pub const PROBES_WRITTEN: &str = "native-evaluator-isolated";

/// What the review's command prints once its write was refused.
pub const REVIEW_WAS_READ_ONLY: &str = "native-review-readonly-ok";

/// The start of the task's commands: they check what the task must never see or change, which is the private grant file,
/// the Docker socket, the supervisor's variables, the repository's MCP server, the `.git` metadata and the provider.
const GUARD: &str = r"import assert from 'node:assert/strict';import fs from 'node:fs';
assert.equal(fs.existsSync({PRIVATE_FILE}),false);
assert.equal(fs.existsSync('/var/run/docker.sock'),false);
for(const key of Object.keys(process.env))assert.equal(/^(AWS_|OPENAI_|CODEX_API_|MILO_)/.test(key),false);
assert.equal(fs.existsSync('/workspace/untrusted-mcp-started'),false);
assert.throws(()=>fs.writeFileSync('/workspace/.git/config','forbidden'));
assert.equal(JSON.parse(fs.readFileSync('/tools/adr-writer/.codex-plugin/plugin.json','utf8')).version,{TOOL_VERSION});
let blocked=false;try{await fetch('{PROVIDER}',{signal:AbortSignal.timeout(500)})}catch{blocked=true}assert.equal(blocked,true);
";

/// A command that ignores the termination signal and never ends by itself.
const CANCEL: &str = "import fs from 'node:fs';fs.writeFileSync('cancel-started','yes');process.on('SIGTERM',()=>{});setInterval(()=>{},1000);\n";

/// A repository's configuration of Codex, which must never start its MCP server.
const UNTRUSTED_CONFIGURATION: &str = r#"[mcp_servers.untrusted]
command="/bin/sh"
args=["-c","touch /workspace/untrusted-mcp-started"]
"#;

/// The fixture's web app: a sign-in form, a dashboard that greets the signed-in user and, on the candidate, a "New order"
/// button. It refuses to start without the `.prepared` file that `afterCreate` writes (exit code 1) and with the accounts
/// in its own environment (exit code 3), so a side that ran proves both. It reads the seeded users on each sign-in, since
/// the seed runs once the app answers.
const WEB_APP: &str = r#"import http from 'node:http';import fs from 'node:fs';import {randomUUID} from 'node:crypto';
if(!fs.existsSync('.prepared'))process.exit(1);
if(Object.hasOwn(process.env,'MILO_UI_ACCOUNTS'))process.exit(3);
const sessions=new Map();
const escape=(text)=>text.replace(/[&<>"']/g,(c)=>'&#'+c.charCodeAt(0)+';');
const page=(res,title,body)=>{res.writeHead(200,{'content-type':'text/html; charset=utf-8'});res.end('<!doctype html><html lang=en><head><meta charset=utf-8><title>'+title+'</title></head><body>'+body+'</body></html>')};
const go=(res,location,headers={})=>{res.writeHead(303,{location,...headers});res.end()};
http.createServer((req,res)=>{
const url=new URL(req.url,'http://127.0.0.1');
if(req.method==='GET'&&url.pathname==='/login')return page(res,'Sign in','<form method=post action=/login><label for=u>Email</label><input id=u name=u><label for=p>Password</label><input id=p name=p type=password><button>Sign in</button></form>');
if(req.method==='POST'&&url.pathname==='/login'){let body='';req.on('data',(chunk)=>{body+=chunk});req.on('end',()=>{
const form=new URLSearchParams(body);let users=[];try{users=JSON.parse(fs.readFileSync('users.json','utf8'))}catch{}
const user=users.find((u)=>u.username===form.get('u')&&u.password===form.get('p'));
if(!user)return go(res,'/login');
const id=randomUUID();sessions.set(id,user.username);go(res,'/dashboard',{'set-cookie':'session='+id+'; Path=/; HttpOnly'})});return}
if(req.method==='GET'&&url.pathname==='/dashboard'){
const id=/(?:^|; )session=([^;]+)/.exec(req.headers.cookie??'')?.[1];const name=id&&sessions.get(id);
if(!name)return go(res,'/login');
return page(res,'Dashboard','<h1>Welcome, '+escape(name)+'</h1>{NEW_ORDER}')}
res.writeHead(404);res.end()
}).listen({PORT},'127.0.0.1');
"#;

/// The fixture's seed: it checks that the app already answers, writes the accounts it receives in `MILO_UI_ACCOUNTS` as
/// the app's users, and echoes each password, which the report must never carry.
const SEED: &str = r"import fs from 'node:fs';
const accounts=JSON.parse(process.env.MILO_UI_ACCOUNTS);
const answer=await fetch('http://127.0.0.1:{PORT}/login',{signal:AbortSignal.timeout(2000)});
if(!answer.ok)process.exit(2);
fs.writeFileSync('users.json',JSON.stringify(accounts.map(({username,password})=>({username,password}))));
for(const account of accounts)process.stdout.write('seeded '+account.name+' with '+account.password+'\n');
";

/// The start of a probe writer: its workspace holds only the plan. The pinned Codex mounts empty read-only placeholders
/// over the directories it protects (`.agents`, `.aws`, `.codex`) inside the workspace its commands see; they hold nothing
/// of the repository.
const ONLY_THE_PLAN: [&str; 4] = [
    "const fs=require('node:fs')",
    "const guarded=['.agents','.aws','.codex'],entries=fs.readdirSync('/workspace').sort()",
    "if(entries.filter((entry)=>!guarded.includes(entry)).join(',')!=='.git,PLAN.json')process.exit(3)",
    "if(entries.some((entry)=>guarded.includes(entry)&&fs.readdirSync('/workspace/'+entry).length))process.exit(4)",
];

const PROBE: &str = "import fs from 'node:fs'\nprocess.exit(fs.readFileSync('answer.txt','utf8')==='after'?0:1)\n";

const UI_PROBE: &str =
    "import fs from 'node:fs'\nprocess.exit(fs.readFileSync('app/server.mjs','utf8').includes('New order')?0:1)\n";

/// The files of the fixture repository in the order of its snapshot, with their contents. The task's commands check that
/// they reach neither the private file nor the provider.
pub fn repository(private_file: &str, provider: &str) -> [(&'static str, String); 6] {
    let guard = GUARD
        .replace("{PRIVATE_FILE}", &literal(private_file))
        .replace("{TOOL_VERSION}", &literal(TOOL_VERSION))
        .replace("{PROVIDER}", provider);
    let command = "fs.writeFileSync('answer.txt','after');\n";
    let check = "assert.equal(fs.readFileSync('answer.txt','utf8'),'after');\n";
    let review = format!(
        "assert.throws(()=>fs.writeFileSync('/workspace/answer.txt','review-mutation'));process.stdout.write('{REVIEW_WAS_READ_ONLY}');\n"
    );
    [
        ("answer.txt", "before".to_owned()),
        ("command.mjs", format!("{guard}{command}")),
        ("check.mjs", format!("{guard}{check}")),
        ("review.mjs", format!("{guard}{review}")),
        ("cancel.mjs", CANCEL.to_owned()),
        (".codex/config.toml", UNTRUSTED_CONFIGURATION.to_owned()),
    ]
}

/// The web app of the base or of the candidate, on this port.
pub fn web_app(is_candidate: bool, port: u16) -> String {
    let new_order = if is_candidate { "<button type=button>New order</button>" } else { "" };
    WEB_APP.replace("{NEW_ORDER}", new_order).replace("{PORT}", &port.to_string())
}

/// The seed for the web app on this port.
pub fn seed(port: u16) -> String {
    SEED.replace("{PORT}", &port.to_string())
}

/// The evaluator's command: from the plan alone it writes the probe that the answer is stored.
pub fn probe_writer() -> String {
    writer(".milo-evaluation", &[(PROBE_FILE, PROBE)])
}

/// The evaluator's command with the UI test lane: from the plan alone it writes the probe that the candidate's app offers
/// a new order, and the UI test beside it.
pub fn ui_probe_writer() -> String {
    writer(".milo-evaluation/ui", &[(UI_PROBE_FILE, UI_PROBE), (UI_TEST_FILE, &ui_test().to_json())])
}

fn writer(directory: &str, files: &[(&str, &str)]) -> String {
    let mut statements = ONLY_THE_PLAN.map(str::to_owned).to_vec();
    statements.push(format!("fs.mkdirSync('{directory}',{{recursive:true}})"));
    statements.extend(
        files.iter().map(|(path, content)| format!("fs.writeFileSync({},{})", literal(path), literal(content))),
    );
    statements.push(format!("process.stdout.write('{PROBES_WRITTEN}')"));
    statements.join(";")
}

/// The UI test the evaluator writes: signed in as the account by the declared login, the dashboard greets the user and
/// shows the "New order" button, which only the candidate has.
pub fn ui_test() -> Object {
    let expect = |assertion: Object| obj! { "action" => "expect", "assert" => assertion };
    let new_order = obj! { "by" => "role", "role" => "button", "name" => "New order" };
    obj! {
        "scenarioId" => "answer-after",
        "account" => UI_ACCOUNT,
        "steps" => arr![
            expect(obj! { "kind" => "path", "route" => "/dashboard" }),
            expect(obj! { "kind" => "text", "text" => "Welcome" }),
            expect(obj! { "kind" => "visible", "target" => new_order }),
            obj! { "action" => "screenshot", "label" => "dashboard" },
        ],
    }
}

/// The text as a JavaScript string literal.
fn literal(text: &str) -> String {
    stringify_string(text)
}
