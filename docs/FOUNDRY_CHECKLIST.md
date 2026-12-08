# Microsoft Foundry checklist

A manual test for an administrator, run once against a real Microsoft Foundry resource before Anvil is given to developers. The automated tests use a local fake model server and never contact Azure, so these steps are the only check of a real resource, its deployments and its roles. Each step says what to do and what to expect. [SETUP.md](SETUP.md) explains every policy key used here.

## Before starting

- A Foundry resource with two deployments: a Claude model for the planner and an OpenAI-compatible model for the executor.
- A test user who is not an administrator of the machine, with the Azure CLI installed.
- `anvil.exe` installed and a policy written from [policy.foundry.example.toml](../policy.foundry.example.toml) with `auth = "entra"`, the planner on `api = "anthropic"` and the executor on `api = "openai"`.

## Steps

| # | do | expect |
|---|---|---|
| 1 | As the test user, without signing in, run `anvil run` in a project folder. | The session does not start. The message says to run `az login`. |
| 2 | Run `az login` as the test user, then `anvil check`. | Every row passes, and the model row names both deployments as served. |
| 3 | Run `anvil run "describe this project"`. | A plan or an answer appears. The request went to the planner deployment on `<resource>.services.ai.azure.com`. |
| 4 | Ask for a small change, such as a new text file, and approve the plan and the change. | The file is written. The build ran on the executor deployment on `<resource>.openai.azure.com`. |
| 5 | Open the session's log ([LOG_FORMAT.md](LOG_FORMAT.md)). | `session_start` holds `windows_user` as `DOMAIN\user` and names both deployments. Each `model_request` line holds the deployment name, its `role` and its token counts. Each `tool_call` line holds the `model` that made the call. No line holds the access token. |
| 6 | Run `anvil check --log <the log file>`. | The log verifies. |
| 7 | Write a draft policy whose `resource` is a name that does not exist, validate it with `anvil check <file>`. | The endpoint row fails with its reason. Nothing is sent to any other host. |
| 8 | On the network boundary, or in a proxy log, look at where the session's requests went. | Only the two Foundry hosts of the resource, plus the sign-in hosts the Azure CLI itself contacts. A draft policy cannot name any other host: `endpoint` together with `provider = "azure-foundry"` is refused by `anvil check <file>`. |
| 9 | Install a policy with `[limits] session_tokens = 20000` and run a session with two requests. | The session ends when the limit is reached, says so on screen, and the log ends with `session_end` and the reason `token_limit`. |
| 10 | Make the build fail twice, for example by asking for a change to a file that does not exist. | The "Stuck" prompt appears and offers keep going, the planner for this step, or stop. Choosing the planner writes an `escalation` line that names the planner deployment. |
| 11 | End `anvil.exe` from Task Manager while an allowed command, such as a long test run, is running. | The command and every process it started end too. |
| 12 | Behind a TLS inspection proxy, run step 3 again. | It works when the proxy's root certificate is in the Windows certificate store or in the file `[model] extra_roots` names, and fails with a certificate error otherwise. |

## The Azure role

Entra sign-in needs a role on the Foundry resource that allows inference. Remove every role from the test user, confirm that step 3 fails with an authorization error from the service, then assign one role at a time and note which of steps 3 and 4 pass:

| role | expected to allow |
|---|---|
| Azure AI User | Both routes of a Foundry resource. |
| Cognitive Services OpenAI User | The OpenAI route. |
| Cognitive Services User | Both routes on resources that predate the Foundry roles. |

Role names and what they grant are Microsoft's and change; confirm them against the current Microsoft Learn page for role-based access control in Foundry, and record the smallest role that passes steps 3 and 4. Give developers that role and no wider one.
