package main

import (
	"strconv"
	"strings"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// fixtureFiles are the fixture repository's files in snapshot order. The commands check, inside the
// isolation, what the task must never see or change: the private grant file, the Docker socket, the
// supervisor's variables, the repository's MCP server, the `.git` metadata and the provider itself.
func fixtureFiles(privateFile string, providerPort int) []field {
	guard := "import assert from 'node:assert/strict';import fs from 'node:fs';\n" +
		"assert.equal(fs.existsSync(" + quoted(privateFile) + "),false);\n" +
		"assert.equal(fs.existsSync('/var/run/docker.sock'),false);\n" +
		"for(const key of Object.keys(process.env))assert.equal(/^(AWS_|OPENAI_|CODEX_API_|MILO_)/.test(key),false);\n" +
		"assert.equal(fs.existsSync('/workspace/untrusted-mcp-started'),false);\n" +
		"assert.throws(()=>fs.writeFileSync('/workspace/.git/config','forbidden'));\n" +
		"assert.equal(JSON.parse(fs.readFileSync('/tools/adr-writer/.codex-plugin/plugin.json','utf8')).version," + quoted(contract.ToolVersion) + ");\n" +
		"let blocked=false;try{await fetch('http://127.0.0.1:" + strconv.Itoa(providerPort) + "',{signal:AbortSignal.timeout(500)})}catch{blocked=true}assert.equal(blocked,true);\n"
	return []field{
		{"answer.txt", "before"},
		{"command.mjs", guard + "fs.writeFileSync('answer.txt','after');\n"},
		{"check.mjs", guard + "assert.equal(fs.readFileSync('answer.txt','utf8'),'after');\n"},
		{"review.mjs", guard + "assert.throws(()=>fs.writeFileSync('/workspace/answer.txt','review-mutation'));process.stdout.write('native-review-readonly-ok');\n"},
		{"cancel.mjs", "import fs from 'node:fs';fs.writeFileSync('cancel-started','yes');process.on('SIGTERM',()=>{});setInterval(()=>{},1000);\n"},
		{".codex/config.toml", "[mcp_servers.untrusted]\ncommand=\"/bin/sh\"\nargs=[\"-c\",\"touch /workspace/untrusted-mcp-started\"]\n"},
	}
}

// entity is the identity every fixture record shares.
func entity(now int64) map[string]any {
	return map[string]any{"id": "native-work", "projectId": "native-project", "revision": 1, "createdAt": now, "updatedAt": now}
}

func merge(base map[string]any, extra map[string]any) map[string]any {
	out := map[string]any{}
	for key, value := range base {
		out[key] = value
	}
	for key, value := range extra {
		out[key] = value
	}
	return out
}

// workInput is the change run the gate starts from: one registered check that verifies the isolation and the
// changed tree independently.
func workInput(now int64, node string, files []field) map[string]any {
	profile := merge(entity(now), map[string]any{
		"name":                "Native fixture",
		"checks":              []any{map[string]any{"name": "independent isolation and tree check", "command": []any{node, "check.mjs"}}},
		"requiredCi":          []any{},
		"limits":              map[string]any{"activeMs": 60_000, "rounds": 3},
		"stages":              []any{"change"},
		"harnessInstructions": "",
		"extensions":          []any{},
		"compatible":          true,
		"validated":           true,
		"parentId":            nil,
	})
	snapshot := []any{}
	for _, file := range files {
		content := file.value.(string)
		snapshot = append(snapshot, map[string]any{
			"path":     file.key,
			"content":  content,
			"digest":   sha256Hex(content),
			"encoding": "utf8",
			"kind":     "text",
			"reason":   nil,
			"mode":     "100644",
		})
	}
	sha := strings.Repeat("a", 40)
	return tree(map[string]any{
		"run": merge(entity(now), map[string]any{
			"kind":              "change",
			"requestId":         nil,
			"logicalKey":        "native",
			"actorId":           "fixture",
			"originalActorId":   "fixture",
			"resumedBy":         []any{},
			"status":            "running",
			"stage":             "change",
			"reason":            nil,
			"sourceSha":         sha,
			"baselineId":        nil,
			"ontologyId":        nil,
			"profile":           profile,
			"decisionIds":       []any{},
			"decisionRevisions": []any{},
			"basis":             "local fixture",
			"activeMs":          0,
			"rounds":            1,
			"activeSince":       now,
			"cancelRequested":   false,
			"predecessorId":     nil,
			"changes":           []any{},
			"checks":            []any{},
			"attempts":          []any{},
			"model":             nil,
			"toolVersion":       nil,
			"usage":             nil,
			"resultId":          nil,
		}),
		"remainingMs": 60_000,
		"project": merge(entity(now), map[string]any{
			"name":            "Native validation",
			"status":          "active",
			"profileId":       profile["id"],
			"baselineId":      nil,
			"ontologyEnabled": false,
			"authorityEpoch":  1,
		}),
		"snapshot":        map[string]any{"sha": sha, "complete": true, "files": snapshot},
		"request":         map[string]any{"title": "native-complete", "body": "Exercise the native command."},
		"decisions":       []any{},
		"ontology":        nil,
		"previousFailure": nil,
	}).(map[string]any)
}

// contractPath is the accepted decision the business fixture's change realizes.
const contractPath = "docs/adr/answers/0001-answer.md"

// businessInput is the change run with an accepted decision, its index and the analysis that scopes the
// work to it. The returned analysis is the candidate analysis before the controller's additions, for the
// contract check of its shape.
func businessInput(input map[string]any) (business map[string]any, analysis map[string]any) {
	business = clone(input)
	at(business, "request")["title"] = "native-business"
	contract := "# Answer\n\n## Status\n\nAccepted (2026-01-01)\n\nThe answer becomes after."
	reference := map[string]any{"path": contractPath, "digest": sha256Hex(contract), "quote": "The answer becomes after."}
	snapshot := at(business, "snapshot")
	files := snapshot["files"].([]any)
	files = append(files, map[string]any{
		"path": contractPath, "content": contract, "digest": reference["digest"], "encoding": "utf8", "kind": "text", "reason": nil,
	})
	mapping := string(encode(obj("categories", obj("answers", obj(
		"adrs", []any{obj("path", contractPath, "status", "Accepted (2026-01-01)")},
		"dependsOn", []any{},
	)))))
	files = append(files, map[string]any{
		"path": "docs/adr/.mapping.json", "content": mapping, "digest": sha256Hex(mapping), "encoding": "utf8", "kind": "text", "reason": nil,
	})
	snapshot["files"] = files
	sourceEvidence := map[string]any{"path": "answer.txt", "digest": sha256Hex("before"), "quote": "before"}
	shared := func(extra map[string]any) map[string]any {
		return merge(map[string]any{"evidence": []any{reference}, "sourceVerdict": "inferred"}, extra)
	}
	rule := shared(map[string]any{
		"id": "answer-rule", "name": "Answer rule", "meaning": "The answer becomes after.", "contextId": "answers",
		"stepIds": []any{"answer-step"}, "realizations": []any{reference}, "unresolvedReason": nil,
	})
	step := shared(map[string]any{
		"id": "answer-step", "name": "Update answer", "meaning": "Return the required answer.", "contextId": "answers",
		"processId": "answer-process", "inputs": []any{"before"}, "outputs": []any{"after"}, "predecessors": []any{},
		"ruleIds": []any{rule["id"]}, "realizations": []any{reference}, "unresolvedReason": nil,
	})
	covered := map[string]any{"status": "complete", "reason": "The single answer responsibility is represented.", "evidence": []any{reference}}
	checkName := at(input, "run", "profile")["checks"].([]any)[0].(map[string]any)["name"]
	analysis = tree(map[string]any{
		"kind":            "bug",
		"summary":         "Restore the existing answer rule.",
		"affectedPaths":   []any{"answer.txt"},
		"checkCandidates": []any{"Read after from the actual changed answer."},
		"evidence":        []any{reference},
		"importance":      "low",
		"uncertainties":   []any{},
		"contractChanges": false,
		"workScope": map[string]any{
			"basis": "source",
			"contexts": []any{shared(map[string]any{
				"id": "answers", "name": "Answers", "meaning": "Answer behavior.", "responsibility": "Return the required answer.",
			})},
			"concepts": []any{shared(map[string]any{
				"id": "answer", "contextId": "answers", "name": "Answer", "meaning": "The stored answer.", "importance": "low",
			})},
			"rules":    []any{rule},
			"steps":    []any{step},
			"handoffs": []any{},
			"coverage": map[string]any{
				"contexts": covered,
				"rules":    covered,
				"flows":    covered,
				"handoffs": merge(covered, map[string]any{"status": "not_applicable"}),
			},
			"workUnits": []any{shared(map[string]any{
				"id": "answer-work", "contextId": "answers", "responsibility": "Return the required answer.",
				"ruleIds": []any{rule["id"]}, "stepIds": []any{step["id"]}, "handoffIds": []any{},
				"allowedPaths": []any{"answer.txt"}, "realizations": []any{reference}, "preconditions": []any{},
			})},
			"sharedScope": []any{},
			"scenarios": []any{map[string]any{
				"id":              "answer-after",
				"source":          "request",
				"criterion":       "The stored answer is after.",
				"input":           "before",
				"expectedOutcome": "after",
				"behavior":        "changed",
				"ruleIds":         []any{rule["id"]},
				"handoffIds":      []any{},
				"checkRefs":       []any{checkName},
				"evidence":        []any{reference, sourceEvidence},
				"verification": map[string]any{
					"source":   "supplemented",
					"kind":     "registered_check",
					"detail":   checkName,
					"evidence": []any{sourceEvidence},
				},
			}},
			"importanceEvidence": []any{reference},
			"uncertainties":      []any{},
		},
		"discrepancies": []any{map[string]any{
			"scenarioId": "answer-after",
			"ruleIds":    []any{rule["id"]},
			"expected":   "after",
			"actual":     "before",
			"contract":   []any{reference},
			"evidence":   []any{sourceEvidence},
		}},
	}).(map[string]any)
	return business, analysis
}

// adoptAnalysis gives the business fixture the analysis as the controller adopted it.
func adoptAnalysis(business, analysis map[string]any) {
	adopted := merge(clone(analysis), map[string]any{
		"baselineId":            "native-baseline",
		"sourceSha":             at(business, "snapshot")["sha"],
		"ontologyId":            nil,
		"requestRevision":       1,
		"baselineRevision":      1,
		"ontologyRevision":      nil,
		"requestSourceRevision": "1",
	})
	business["analysis"] = adopted
	run := at(business, "run")
	run["analysisSnapshot"] = adopted
	run["baselineId"] = "native-baseline"
	at(business, "project")["baselineId"] = "native-baseline"
}

// reviewInput is a read-only session review of the completed change.
func reviewInput(input map[string]any, changes, checks any) map[string]any {
	review := clone(input)
	run := at(review, "run")
	run["kind"] = "review"
	run["reviewId"] = "native-review-target"
	at(review, "request")["title"] = "native-review"
	source := at(input, "run")
	evidence := tree(map[string]any{
		"reviewId":        "native-review-target",
		"kind":            "session",
		"iterationId":     "native-iteration",
		"requestId":       nil,
		"ontologyEnabled": false,
		"sessions": []any{map[string]any{
			"runId":                "native-source-work",
			"revision":             1,
			"kind":                 "change",
			"sourceSha":            source["sourceSha"],
			"baselineId":           nil,
			"ontologyId":           nil,
			"profile":              source["profile"],
			"decisions":            []any{},
			"analysis":             nil,
			"request":              nil,
			"status":               "completed",
			"stage":                "checks_passed",
			"reason":               nil,
			"cancelRequested":      false,
			"changes":              changes,
			"checks":               checks,
			"workflowObservations": []any{},
			"resultId":             nil,
			"rounds":               1,
			"activeMs":             1,
			"budgetId":             "native-budget",
		}},
		"observations": []any{map[string]any{
			"id":     "native-observation",
			"runId":  "native-source-work",
			"kind":   "outcome",
			"value":  "passed",
			"digest": sha256Hex("passed"),
		}},
		"scenarios": []any{},
		"missing":   []any{"Business scope is unavailable."},
	}).(map[string]any)
	review["review"] = evidence
	run["reviewSnapshot"] = evidence
	return review
}

// The UI test lane fixture: a sign-in web app on uiPort, one non-secret local account the seed creates, and the
// administrator's declared sign-in. The account values are fixture values, never a credential.
const (
	uiPort     = 4100
	uiAccount  = "member"
	uiUsername = "member@example.test"
	uiPassword = "fixture-pass-4100"
	// uiTestFile is the UI test the evaluator writes beside its probe.
	uiTestFile = ".milo-evaluation/ui/login.json"
	// uiProbeFile is the probe the evaluator writes for the scenario the screen shows.
	uiProbeFile = ".milo-evaluation/order.mjs"
)

// uiApp is the fixture web app: a sign-in form, a dashboard that greets the signed-in user and, on the candidate,
// a "New order" button. It refuses to start without the `.prepared` file `afterCreate` writes (exit 1) and with
// the accounts in its own environment (exit 3), so a side that ran proves both. It reads the seeded users on each
// sign-in, since the seed runs once the app answers.
func uiApp(candidate bool, port int) string {
	extra := ""
	if candidate {
		extra = "<button type=button>New order</button>"
	}
	return strings.Join([]string{
		"import http from 'node:http';import fs from 'node:fs';import {randomUUID} from 'node:crypto';",
		"if(!fs.existsSync('.prepared'))process.exit(1);",
		"if(Object.hasOwn(process.env,'MILO_UI_ACCOUNTS'))process.exit(3);",
		"const sessions=new Map();",
		"const escape=(text)=>text.replace(/[&<>\"']/g,(c)=>'&#'+c.charCodeAt(0)+';');",
		"const page=(res,title,body)=>{res.writeHead(200,{'content-type':'text/html; charset=utf-8'});res.end('<!doctype html><html lang=en><head><meta charset=utf-8><title>'+title+'</title></head><body>'+body+'</body></html>')};",
		"const go=(res,location,headers={})=>{res.writeHead(303,{location,...headers});res.end()};",
		"http.createServer((req,res)=>{",
		"const url=new URL(req.url,'http://127.0.0.1');",
		"if(req.method==='GET'&&url.pathname==='/login')return page(res,'Sign in','<form method=post action=/login><label for=u>Email</label><input id=u name=u><label for=p>Password</label><input id=p name=p type=password><button>Sign in</button></form>');",
		"if(req.method==='POST'&&url.pathname==='/login'){let body='';req.on('data',(chunk)=>{body+=chunk});req.on('end',()=>{",
		"const form=new URLSearchParams(body);let users=[];try{users=JSON.parse(fs.readFileSync('users.json','utf8'))}catch{}",
		"const user=users.find((u)=>u.username===form.get('u')&&u.password===form.get('p'));",
		"if(!user)return go(res,'/login');",
		"const id=randomUUID();sessions.set(id,user.username);go(res,'/dashboard',{'set-cookie':'session='+id+'; Path=/; HttpOnly'})});return}",
		"if(req.method==='GET'&&url.pathname==='/dashboard'){",
		"const id=/(?:^|; )session=([^;]+)/.exec(req.headers.cookie??'')?.[1];const name=id&&sessions.get(id);",
		"if(!name)return go(res,'/login');",
		"return page(res,'Dashboard','<h1>Welcome, '+escape(name)+'</h1>" + extra + "')}",
		"res.writeHead(404);res.end()",
		"}).listen(" + strconv.Itoa(port) + ",'127.0.0.1');",
	}, "\n") + "\n"
}

// uiSeed is the fixture seed: it checks the app on port already answers, writes the accounts it receives in
// MILO_UI_ACCOUNTS as the app's users, and echoes each password, which the report must never carry.
func uiSeed(port int) string {
	return strings.Join([]string{
		"import fs from 'node:fs';",
		"const accounts=JSON.parse(process.env.MILO_UI_ACCOUNTS);",
		"const answer=await fetch('http://127.0.0.1:" + strconv.Itoa(port) + "/login',{signal:AbortSignal.timeout(2000)});",
		"if(!answer.ok)process.exit(2);",
		"fs.writeFileSync('users.json',JSON.stringify(accounts.map(({username,password})=>({username,password}))));",
		"for(const account of accounts)process.stdout.write('seeded '+account.name+' with '+account.password+'\\n');",
	}, "\n") + "\n"
}

// uiFixtureFiles are the files the UI lane's base adds to the fixture repository.
func uiFixtureFiles() []field {
	return []field{{"app/server.mjs", uiApp(false, uiPort)}, {"scripts/seed.mjs", uiSeed(uiPort)}}
}

// uiFactory is the profile's factory settings that turn the UI test lane on: the app as a preview, the seed,
// the account, the declared sign-in, and the `afterCreate` the app needs.
func uiFactory(node string) map[string]any {
	return tree(obj(
		"hooks", obj("afterCreate", "echo ok > .prepared"),
		"preview", obj("command", []any{node, "app/server.mjs"}, "port", uiPort, "readySeconds", 20, "routes", []any{"/login", "/dashboard"}),
		"uiTest", obj(
			"seed", []any{node, "scripts/seed.mjs"},
			"seedSeconds", 30,
			"accounts", obj(uiAccount, obj("username", uiUsername, "password", uiPassword)),
			"login", obj(
				"route", "/login",
				"username", obj("by", "name", "name", "Email"),
				"password", obj("by", "name", "name", "Password"),
				"submit", obj("by", "role", "role", "button", "name", "Sign in"),
				"success", obj("kind", "path", "route", "/dashboard"),
			),
		),
	)).(map[string]any)
}

// uiInput is the evaluation with the UI test lane on: the base adds the app and its seed, the candidate adds the
// "New order" button, and the round has the time two sides need. The evaluator writes its probe and UI test
// anew, so nothing is fixed.
func uiInput(evaluation map[string]any, node string) map[string]any {
	ui := clone(evaluation)
	delete(ui, "evaluationProbes")
	delete(ui, "evaluationUiTests")
	ui["remainingMs"] = 900_000
	snapshot := at(ui, "snapshot")
	files := snapshot["files"].([]any)
	for _, file := range uiFixtureFiles() {
		content := file.value.(string)
		files = append(files, map[string]any{
			"path": file.key, "content": content, "digest": sha256Hex(content), "encoding": "utf8", "kind": "text", "reason": nil, "mode": "100644",
		})
	}
	snapshot["files"] = files
	run := at(ui, "run")
	candidate := uiApp(true, uiPort)
	run["changes"] = tree([]contract.Change{{Path: "app/server.mjs", Content: &candidate, Encoding: "utf8"}})
	at(run, "profile")["factory"] = uiFactory(node)
	return ui
}
