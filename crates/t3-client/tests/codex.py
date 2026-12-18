#!/usr/bin/env python3
"""A scripted Codex stdio provider. It never executes the command it asks about."""
import json
import os
import sys
import uuid

if "--version" in sys.argv:
    print("codex-cli 0.200.0")
    sys.exit()
if "app-server" not in sys.argv:
    sys.exit(1)


def send(**frame):
    print(json.dumps(frame), flush=True)


def notify(method, **params):
    send(method=method, params=dict(threadId=thread, **params))


def agent_text(suffix):
    notify("item/agentMessage/delta", turnId=turn["id"], itemId=item["id"], delta=suffix)
    item["text"] += suffix


def finish(status):
    notify("turn/completed", turn=dict(turn, status=status))


for line in sys.stdin:
    frame = json.loads(line)
    if "id" not in frame:
        continue
    method = frame.get("method")
    params = frame.get("params", {})
    if method is None:
        if frame["id"] == 98:
            answers = frame.get("result", {}).get("answers", {})
            ok = answers == {"color": {"answers": ["Blue"]}, "name": {"answers": ["Sky"]}}
            finish("completed" if ok else "failed")
        elif frame.get("result", {}).get("decision") == "decline":
            agent_text(" declined")
            notify("item/completed", turnId=turn["id"], item=item, completedAtMs=2000)
            finish("completed")
        else:
            finish("failed")
        continue

    def reply(**result):
        send(id=frame["id"], result=result)

    if method == "initialize":
        reply(userAgent="test/0.200.0", codexHome=os.getcwd(), platformFamily="unix", platformOs="linux")
    elif method == "model/list":
        reply(data=[dict(id="gpt-5.4", model="gpt-5.4", displayName="GPT-5.4", description="Test",
              hidden=False, isDefault=True, defaultReasoningEffort="medium", supportedReasoningEfforts=[],
              inputModalities=["text"], supportsPersonality=False, upgrade=None, upgradeInfo=None,
              availabilityNux=None, additionalSpeedTiers=[])], nextCursor=None)
    elif method == "account/read":
        reply(account={"type": "apiKey"}, requiresOpenaiAuth=True)
    elif method == "config/read":
        reply(config={}, origins={})
    elif method in ("thread/start", "thread/resume"):
        thread = params.get("threadId", str(uuid.uuid4()))
        cwd = params.get("cwd") or os.getcwd()
        reply(thread=dict(id=thread, preview="", cwd=cwd, createdAt=1, updatedAt=1, turns=[],
                          sessionId=thread, projectId=None, ephemeral=False, modelProvider="openai",
                          cliVersion="0.200.0", source="cli", path=None, gitInfo=None, name=None,
                          status={"type": "idle"}, agentNickname=None, agentRole=None),
              model="gpt-5.4", modelProvider="openai", cwd=cwd,
              approvalPolicy="on-request", approvalsReviewer="user", reasoningEffort=None,
              serviceTier=None, sandbox={"type": "readOnly"})
    elif method == "turn/start":
        thread = params["threadId"]
        turn = dict(id=str(uuid.uuid4()), items=[], itemsView="notLoaded", status="inProgress",
                    error=None, startedAt=1, completedAt=None, durationMs=None)
        reply(turn=turn)
        notify("turn/started", turn=turn)
        if any("ask" in part.get("text", "") for part in params["input"]):
            thought = dict(type="reasoning", id="summary", summary=["Checking the fixture"], content=[])
            notify("item/started", turnId=turn["id"], item=dict(thought, summary=[]), startedAtMs=1000)
            notify("item/completed", turnId=turn["id"], item=thought, completedAtMs=1100)
            command = dict(type="commandExecution", id="cmd-demo", command="echo sample",
                           cwd=os.getcwd(), status="inProgress", commandActions=[], source="agent", processId=None,
                           aggregatedOutput=None, exitCode=None, durationMs=None)
            notify("item/started", turnId=turn["id"], item=command, startedAtMs=1200)
            notify("item/completed", turnId=turn["id"],
                   item=dict(command, status="completed", aggregatedOutput="sample", exitCode=0, durationMs=20), completedAtMs=1220)
            change = dict(type="fileChange", id="edit-demo", status="inProgress",
                          changes=[dict(path="example.rs", kind=dict(type="update",move_path=None),
                                        diff="@@ -1 +1 @@\n-before\n+after\n")])
            notify("item/started", turnId=turn["id"], item=change, startedAtMs=1230)
            notify("item/completed", turnId=turn["id"],item=dict(change,status="completed"), completedAtMs=1250)
            item = dict(type="agentMessage", id="greeting", text="")
            notify("item/started", turnId=turn["id"], item=item, startedAtMs=1000)
            agent_text("hello")
            send(id=97, method="item/commandExecution/requestApproval",
                 params=dict(threadId=thread, turnId=turn["id"], itemId="cmd",
                             command="echo sandbox", cwd=os.getcwd(), startedAtMs=1500))
        elif any("question" in part.get("text", "") for part in params["input"]):
            send(id=98, method="item/tool/requestUserInput",
                 params=dict(threadId=thread, turnId=turn["id"], itemId="question-demo", isBlocking=True,
                             questions=[dict(id="color", header="Color", question="Which color?",
                                             options=[dict(label="Blue", description="Ocean")]),
                                        dict(id="name", header="Name", question="What name?", options=None)]))
    elif method == "turn/interrupt":
        reply()
        finish("interrupted")
    else:
        reply(data=[], nextCursor=None)
