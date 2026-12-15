# Changelog

## [0.7.0](https://github.com/seemopz/hyperhq/compare/v0.6.0...v0.7.0) (2026-12-09)


### Features

* **board:** list view, newest activity first, with read receipts ([#166](https://github.com/seemopz/hyperhq/issues/166)) ([869e4a9](https://github.com/seemopz/hyperhq/commit/869e4a9781ce965f05324190382b4272ef1243b3))
* **chat:** measure how long people wait for chat answers ([#163](https://github.com/seemopz/hyperhq/issues/163)) ([779dc94](https://github.com/seemopz/hyperhq/commit/779dc94b700d3949016dc3a47cc240afb7eae8f9))
* **projects:** clone private GitHub repositories with a token from the vault ([#168](https://github.com/seemopz/hyperhq/issues/168)) ([44705dc](https://github.com/seemopz/hyperhq/commit/44705dce71487077b881f59dbbf41d482dc03b25))
* **runs:** one shared Cargo build dir per agent ([#167](https://github.com/seemopz/hyperhq/issues/167)) ([e90083c](https://github.com/seemopz/hyperhq/commit/e90083c02fa7cb3e75c87621e76f52f54e3bdd7c))
* **runs:** steer comments into the running task run, or interrupt it ([#165](https://github.com/seemopz/hyperhq/issues/165)) ([d9690a9](https://github.com/seemopz/hyperhq/commit/d9690a9f1ec94e50d50fd56d0c0a4be3652b104d))


### Bug Fixes

* **db:** list the migrations in number order, renumber repo_secret to 047 ([#172](https://github.com/seemopz/hyperhq/issues/172)) ([498c1ec](https://github.com/seemopz/hyperhq/commit/498c1ecbb93cd0691b48511c07400966256e5f35))

## [0.6.0](https://github.com/seemopz/hyperhq/compare/v0.5.0...v0.6.0) (2026-12-07)


### Features

* agent steps and Markdown in chats, git author per project ([#157](https://github.com/seemopz/hyperhq/issues/157)) ([064cfb3](https://github.com/seemopz/hyperhq/commit/064cfb3012fd6a44bc896db73d5d64b993e0d975))
* **gates:** server_read and server_run through HyperGate ([#147](https://github.com/seemopz/hyperhq/issues/147)) ([88603f4](https://github.com/seemopz/hyperhq/commit/88603f463e4a21cb03ab440c246f61649f30ea5b))
* **gates:** server_session through HyperGate ([#149](https://github.com/seemopz/hyperhq/issues/149)) ([310c899](https://github.com/seemopz/hyperhq/commit/310c899deb4f37542ff140e92d88acc4831262d4))
* **ops:** deploy pull request builds with hyperhq-update --pr ([#154](https://github.com/seemopz/hyperhq/issues/154)) ([240c52f](https://github.com/seemopz/hyperhq/commit/240c52fa74eb335ea0d68828b03cb7f5e6299db7))
* **runs:** tasks as sessions - one run per agent and task, resume by default ([#159](https://github.com/seemopz/hyperhq/issues/159)) ([a247618](https://github.com/seemopz/hyperhq/commit/a2476187293aa6dd6b2efb796c75ef991b89750f))


### Bug Fixes

* **projects:** close what project removal left open ([#150](https://github.com/seemopz/hyperhq/issues/150)) ([f73dc17](https://github.com/seemopz/hyperhq/commit/f73dc17890418b069b9af5baf6a75c8f1bec3a24))
* **tasks:** agents cannot set a task with open sub-tasks to done ([#152](https://github.com/seemopz/hyperhq/issues/152)) ([c4e6770](https://github.com/seemopz/hyperhq/commit/c4e6770d2850a0cee2a06c53491f6b617537eafa))


### Performance Improvements

* **tests:** cut the CI test time ([#156](https://github.com/seemopz/hyperhq/issues/156)) ([82e9b22](https://github.com/seemopz/hyperhq/commit/82e9b2259919358ae94b73a936f1d252fc7bfb00))

## [0.5.0](https://github.com/seemopz/hyperhq/compare/v0.4.0...v0.5.0) (2026-12-02)


### ⚠ BREAKING CHANGES

* **secrets:** grant a secret to everyone, a department or an agent ([#136](https://github.com/seemopz/hyperhq/issues/136))

### Features

* **admin:** add password-set to reset a local password from the server ([#137](https://github.com/seemopz/hyperhq/issues/137)) ([f2f151f](https://github.com/seemopz/hyperhq/commit/f2f151f042bb438fc939ce17b75ba401d47b0dd2))
* **mac:** hyperhq mac sets up and looks after the runner VM ([#142](https://github.com/seemopz/hyperhq/issues/142)) ([639dd48](https://github.com/seemopz/hyperhq/commit/639dd487291c0a8b093237d8d731058e9f73382d))
* **mcp:** let agents search earlier work ([#143](https://github.com/seemopz/hyperhq/issues/143)) ([981c322](https://github.com/seemopz/hyperhq/commit/981c322f89bb57288d81ea5978de64eef2091e9e))
* **permissions:** per-agent permission mode and cards for auto mode blocks ([#144](https://github.com/seemopz/hyperhq/issues/144)) ([6841344](https://github.com/seemopz/hyperhq/commit/68413444598b10f40587ab05c72513dd46ea8fd7))
* **projects:** archive and delete projects ([#141](https://github.com/seemopz/hyperhq/issues/141)) ([bd42d2b](https://github.com/seemopz/hyperhq/commit/bd42d2b6bed48e7c207b6c192f6c05cd6624e7bb))
* **routines:** optionally pass the webhook body to the task ([#135](https://github.com/seemopz/hyperhq/issues/135)) ([7e56de9](https://github.com/seemopz/hyperhq/commit/7e56de97011d6f37ce78c67836a46d2dff071f9f))
* **runner:** hyperhq ui to read, click and type on a Mac runner ([#138](https://github.com/seemopz/hyperhq/issues/138)) ([058632e](https://github.com/seemopz/hyperhq/commit/058632e6699dda1734f0e8f8a4b081bbf2a2c24e))
* **secrets:** grant a secret to everyone, a department or an agent ([#136](https://github.com/seemopz/hyperhq/issues/136)) ([f0da260](https://github.com/seemopz/hyperhq/commit/f0da260078bbe797374a74f40610d73bd2362789))
* **tasks:** attach files to a task ([#140](https://github.com/seemopz/hyperhq/issues/140)) ([5fb8684](https://github.com/seemopz/hyperhq/commit/5fb8684325c1b9ec4e8a2b9297771b5d84a87e5b))
* **tasks:** reopen a done task on a comment and let mentioned agents take over ([#131](https://github.com/seemopz/hyperhq/issues/131)) ([5cabd59](https://github.com/seemopz/hyperhq/commit/5cabd59389e61f0258a82b61f59c0a533162ca67))


### Bug Fixes

* **chat:** finish starting a chat when its request is dropped ([#127](https://github.com/seemopz/hyperhq/issues/127)) ([e2a60e1](https://github.com/seemopz/hyperhq/commit/e2a60e130bedf9dc5f00c570d9b975c216491ec7))
* **hosts:** quote a ' in the ssh config path for git and rsync ([#130](https://github.com/seemopz/hyperhq/issues/130)) ([f5d2cc5](https://github.com/seemopz/hyperhq/commit/f5d2cc599b1db0b6d2e5f5d3cefaad7a5236cccc))
* **mcp:** load HyperHQ's tools upfront ([#134](https://github.com/seemopz/hyperhq/issues/134)) ([81362b3](https://github.com/seemopz/hyperhq/commit/81362b3de78cc1f734007219e0802bac335fce2f))
* **runner:** close the three S5 open points ([#139](https://github.com/seemopz/hyperhq/issues/139)) ([3f74bbf](https://github.com/seemopz/hyperhq/commit/3f74bbf9fbbd4f7b6d98bc1649b6ae9bcca226e4))
* **sudo:** refuse request_sudo in review and triage runs ([#146](https://github.com/seemopz/hyperhq/issues/146)) ([b2bc2cf](https://github.com/seemopz/hyperhq/commit/b2bc2cf24efcfada25aabfbb54965fa65773bf84))

## [0.4.0](https://github.com/seemopz/hyperhq/compare/v0.3.0...v0.4.0) (2026-12-01)


### Features

* **hosts:** remote host leftovers: queue reason, task-to-host binding, review minors ([#105](https://github.com/seemopz/hyperhq/issues/105)) ([63882d1](https://github.com/seemopz/hyperhq/commit/63882d13baaeb29d507734dcb3a166e2db9d3aa9))
* **notify:** sub-task notices through the coordinator ([#126](https://github.com/seemopz/hyperhq/issues/126)) ([edef985](https://github.com/seemopz/hyperhq/commit/edef9859a7640a98f2293011b4001263a8bbd33c))
* **questions:** decision cards with options for ask_human ([#125](https://github.com/seemopz/hyperhq/issues/125)) ([dd3d83d](https://github.com/seemopz/hyperhq/commit/dd3d83ddc909b81cb7e7b2f655b87d1e68db4c26))
* **runner:** launcher, cleanup after a run and macOS release (S4b-2) ([#122](https://github.com/seemopz/hyperhq/issues/122)) ([d09d855](https://github.com/seemopz/hyperhq/commit/d09d855218bc896c132cac5e434db22fe2f554e1))
* **runner:** remote runs on runners (S2b) ([#116](https://github.com/seemopz/hyperhq/issues/116)) ([e55126a](https://github.com/seemopz/hyperhq/commit/e55126a549daf9a8e612445fb22ae03400192e25))
* **runner:** run agents under Seatbelt on the runner (S4a) ([#118](https://github.com/seemopz/hyperhq/issues/118)) ([98106e6](https://github.com/seemopz/hyperhq/commit/98106e6696839f094b2347eeda35d10bf55812a3))
* **runner:** runner records, pairing and run_on (S2a) ([#115](https://github.com/seemopz/hyperhq/issues/115)) ([e81a2a4](https://github.com/seemopz/hyperhq/commit/e81a2a439be478042c80648817be48ed524ddc57))
* **runner:** seams for remote runs (S1) ([#113](https://github.com/seemopz/hyperhq/issues/113)) ([0879f44](https://github.com/seemopz/hyperhq/commit/0879f441aabeb938709d463919fe6653b614368f))
* **runner:** sudo approvals and the root helper (S5) ([#124](https://github.com/seemopz/hyperhq/issues/124)) ([4b8c51c](https://github.com/seemopz/hyperhq/commit/4b8c51cfd14c1f538bcfb984a07dabce856f8371))
* **runner:** the hyperhq runner program (S3) ([#117](https://github.com/seemopz/hyperhq/issues/117)) ([d58fe0b](https://github.com/seemopz/hyperhq/commit/d58fe0bde645d73c282a419c9e7e6bc891d57868))
* **telegram:** answer an open question without a reply ([#119](https://github.com/seemopz/hyperhq/issues/119)) ([5ea659c](https://github.com/seemopz/hyperhq/commit/5ea659c6e130c9b278a838c2ffc76ff2278fb50f))
* **telegram:** buttons for gate requests, agent changes and delivery reviews ([#114](https://github.com/seemopz/hyperhq/issues/114)) ([5dfb6a0](https://github.com/seemopz/hyperhq/commit/5dfb6a092fc5359b73b0e49bdd225aacefaa3bc9))
* **telegram:** chat with an agent ([#120](https://github.com/seemopz/hyperhq/issues/120)) ([70d89b5](https://github.com/seemopz/hyperhq/commit/70d89b5405a8073915f92487a8798f00ee1826ad))
* **telegram:** decide approvals, plans and mail drafts with buttons ([#102](https://github.com/seemopz/hyperhq/issues/102)) ([ddaf546](https://github.com/seemopz/hyperhq/commit/ddaf546d00e962b0f993d9ba84623c74cc978b8c))
* **web:** open questions on the task creator's timeline lane ([#109](https://github.com/seemopz/hyperhq/issues/109)) ([0d3adad](https://github.com/seemopz/hyperhq/commit/0d3adad5a90ef1c50e43f3d3c91390534f5ad3e5))


### Bug Fixes

* **credentials:** try a refused credential again after 30 minutes ([#104](https://github.com/seemopz/hyperhq/issues/104)) ([f987a3d](https://github.com/seemopz/hyperhq/commit/f987a3d1afb6a40aab815c8b40e308b774edf14e))
* **runner:** fixes from the VM spike and review (S4b-1) ([#121](https://github.com/seemopz/hyperhq/issues/121)) ([3729c70](https://github.com/seemopz/hyperhq/commit/3729c70edebf0b7fae0dc7469f4cbbee51c382c4))
* **telegram:** slice 1 leftovers ([#101](https://github.com/seemopz/hyperhq/issues/101)) ([149608e](https://github.com/seemopz/hyperhq/commit/149608e81d7c695564f0efc33ea41211113f5f0a))

## [0.3.0](https://github.com/seemopz/hyperhq/compare/v0.2.0...v0.3.0) (2026-11-20)


### Features

* **hosts:** remote hosts for agents over SSH ([#98](https://github.com/seemopz/hyperhq/issues/98)) ([a99590e](https://github.com/seemopz/hyperhq/commit/a99590e951c20431136b416001dcd08b10d6368d))
* **web:** dashboard timeline of runs, waits and decisions ([#96](https://github.com/seemopz/hyperhq/issues/96)) ([e61da1a](https://github.com/seemopz/hyperhq/commit/e61da1ab7c7f2f7c71e913906ee5b932cd5de465))
* **web:** live tokens and last tool, "blocks N more" and gate and review marks on the dashboard ([#99](https://github.com/seemopz/hyperhq/issues/99)) ([00c3748](https://github.com/seemopz/hyperhq/commit/00c374803e966377e6b6f75f4e2097ee1e5d488d))
* **web:** show a reload hint when the server runs a newer version ([#94](https://github.com/seemopz/hyperhq/issues/94)) ([9ea0477](https://github.com/seemopz/hyperhq/commit/9ea04775f3b88e5cf7f08c6e2c26a140e33b0eba))

## [0.2.0](https://github.com/seemopz/hyperhq/compare/v0.1.0...v0.2.0) (2026-11-17)


### Features

* **telegram:** reply to notifications to comment on tasks ([#91](https://github.com/seemopz/hyperhq/issues/91)) ([76d5538](https://github.com/seemopz/hyperhq/commit/76d55387638eba53f0b2f356fb977d50d87b9a86))

## 0.1.0 (2026-11-17)


### ⚠ BREAKING CHANGES

* **notify:** `admin account-add`, `admin account-unpause` and `company-add --account` are gone, and `/health` drops `worker.paused_until_ms`. The previous binary refuses the migrated instance database; roll back with `admin rollback --restore <snapshot>`.
* **credentials:** `admin account-add`, `admin account-unpause` and `company-add --account` are gone, and `/health` drops `worker.paused_until_ms`. The previous binary refuses the migrated instance database; roll back with `admin rollback --restore <snapshot>`.
* **workspace:** crate, binary, config paths (/etc/hyperhq), systemd units, HTTP headers, cookies and MCP tool names now use hyperhq.

### Features

* **agents:** generated pixel avatars with a per-agent reroll ([#43](https://github.com/seemopz/hyperhq/issues/43)) ([71a98d1](https://github.com/seemopz/hyperhq/commit/71a98d12eb1e6fff317ad4ca99b0f627237c3945))
* **agents:** let an agent propose a new agent for a person to create ([#85](https://github.com/seemopz/hyperhq/issues/85)) ([2a43c9e](https://github.com/seemopz/hyperhq/commit/2a43c9eeecfa570b61b5477b21712b6202d90a5b))
* **agents:** pick the department when creating an agent ([#31](https://github.com/seemopz/hyperhq/issues/31)) ([320bec1](https://github.com/seemopz/hyperhq/commit/320bec1588e37807373261b4fb4553ceeb431869))
* **auth:** rename usernames ([0a48041](https://github.com/seemopz/hyperhq/commit/0a48041da726482ee3e0892a4ce273e488320077))
* **auth:** usernames as the login, LDAP linked by entryUUID ([1391b2a](https://github.com/seemopz/hyperhq/commit/1391b2a209e778a7233f32ea0187137e4b4dddf3))
* **auth:** usernames as the only login ([f41d232](https://github.com/seemopz/hyperhq/commit/f41d232324a413f8a8153ab61d390b4da96b2c5f))
* **authz:** drop the viewer role and the LDAP company mapping ([d6064c2](https://github.com/seemopz/hyperhq/commit/d6064c21ee8fd4ab10a9d0622167b1f5fc9e3abb))
* **cli:** Claude CLI updates from a System inbox ([02f2aa3](https://github.com/seemopz/hyperhq/commit/02f2aa3fe80fac9be8dd052d017515a30404d1fd))
* **cli:** daily version check, System inbox and one-click CLI install ([ba9267c](https://github.com/seemopz/hyperhq/commit/ba9267c94ff130f9ab70dd466e313d3a5e793b07))
* **costs:** show usage by Claude credential ([#76](https://github.com/seemopz/hyperhq/issues/76)) ([4cabbef](https://github.com/seemopz/hyperhq/commit/4cabbefed60c920c88ab2a2ad1527b74d101c678))
* **credentials:** ordered Claude credentials per company and department, switch on used-up credit ([#42](https://github.com/seemopz/hyperhq/issues/42)) ([e25d2e8](https://github.com/seemopz/hyperhq/commit/e25d2e88e3f4ce4179f6eb0e0585b31cb3bc8aaf))
* **front:** one company per instance with a slug-free public API ([1423993](https://github.com/seemopz/hyperhq/commit/142399307df1932ab161730b37699157388e4067))
* **front:** report sandbox off as degraded, list health problems ([835e671](https://github.com/seemopz/hyperhq/commit/835e671582db14f6bf5c2c38fedb31d4eb62afee))
* HyperHQ v1 (renamed from GuildHQ) ([f6e2e97](https://github.com/seemopz/hyperhq/commit/f6e2e979bc11327cf7421de0ff7ca74ccbbc9203))
* **ldap:** disable accounts whose directory entry is gone ([ef3eaf5](https://github.com/seemopz/hyperhq/commit/ef3eaf523850fcb2fda1a0f06b45581dbb13abf3))
* **ldap:** link directory accounts by entryUUID ([e70cef2](https://github.com/seemopz/hyperhq/commit/e70cef2175b6094e0f4b46ee3db875bdc497780b))
* live status, run cost, inbox sender and set_title for the terminal UI ([#41](https://github.com/seemopz/hyperhq/issues/41)) ([19aa208](https://github.com/seemopz/hyperhq/commit/19aa208a9f827882ec790dc6a6d826265b9a21e0))
* mandatory sandbox and worker watchdog (org model step 2) ([8eac1d2](https://github.com/seemopz/hyperhq/commit/8eac1d2fce1e573826dd48e7993a63f37abd96f2))
* **members:** admins see accounts missing from the directory ([#28](https://github.com/seemopz/hyperhq/issues/28)) ([c89d499](https://github.com/seemopz/hyperhq/commit/c89d499bc5c26ed6c39dcb92a3864ca1e7044b98))
* **notify:** set the Telegram bot, SMTP and public URL on the System page ([#45](https://github.com/seemopz/hyperhq/issues/45)) ([9b25ad1](https://github.com/seemopz/hyperhq/commit/9b25ad177bbd6d4dbc55a1cbffc212dc015def2b))
* one company per instance (org model step 1) ([2c80c97](https://github.com/seemopz/hyperhq/commit/2c80c97fb84b75c699a2064627de53082e451714))
* **org:** departments ([#18](https://github.com/seemopz/hyperhq/issues/18)) ([f57971f](https://github.com/seemopz/hyperhq/commit/f57971f511c02b726529ef9e197e96f72a236dc6))
* **org:** grants, department budgets and run limit ([#22](https://github.com/seemopz/hyperhq/issues/22)) ([91e4461](https://github.com/seemopz/hyperhq/commit/91e4461c10ef848e4e5fb9d38dfe56396f7d798e))
* **org:** one central visible check for API and MCP reads ([#23](https://github.com/seemopz/hyperhq/issues/23)) ([71883e4](https://github.com/seemopz/hyperhq/commit/71883e456f1807ce5ec12b2e37c79282aba68549))
* **org:** private notes ([#29](https://github.com/seemopz/hyperhq/issues/29)) ([714dcca](https://github.com/seemopz/hyperhq/commit/714dcca0cbb6da0b43c81546d9923a4358305482))
* **runs:** a queued retry shows when it will run ([#32](https://github.com/seemopz/hyperhq/issues/32)) ([da95108](https://github.com/seemopz/hyperhq/commit/da951084dfebe8315c3675bf7de5b88d146f5ab6))
* **search:** company-wide full-text search ([#89](https://github.com/seemopz/hyperhq/issues/89)) ([35710ca](https://github.com/seemopz/hyperhq/commit/35710ca384c11f978cda2f464af696dad0b44e13))
* **setup:** add first-run wizard `hyperhq setup` ([e401fdf](https://github.com/seemopz/hyperhq/commit/e401fdf33d0972ca0fec79210d6a6d784c34f9f1))
* **setup:** ask for a username, suggest admin ([91bf2c4](https://github.com/seemopz/hyperhq/commit/91bf2c4ff3d48e08e4eccae115b473030e09cc40))
* **setup:** first-run wizard `hyperhq setup` ([af751a6](https://github.com/seemopz/hyperhq/commit/af751a6ea387f2c1332a0736e189f71130dcb4f3))
* **setup:** suggest the newest CLI, pick the account kind by number, store the probe token ([a6fb960](https://github.com/seemopz/hyperhq/commit/a6fb960bd17e245589979b197d9020fdb9662cfd))
* **tasks:** let people add a sub-task from the task view ([#87](https://github.com/seemopz/hyperhq/issues/87)) ([a753065](https://github.com/seemopz/hyperhq/commit/a753065b572535fb44490268b33d3513c9a28eaf))
* **web:** dashboard page ([#88](https://github.com/seemopz/hyperhq/issues/88)) ([c5c2efd](https://github.com/seemopz/hyperhq/commit/c5c2efdecb23b06cb9067f76df98bf7c94f900fb))
* **web:** group the admin menu and add connector presets that keep the merge lock ([#48](https://github.com/seemopz/hyperhq/issues/48)) ([fbddde3](https://github.com/seemopz/hyperhq/commit/fbddde340824bf2528483e33eb64714a4791cf6c))
* **web:** System view for notices and Claude CLI updates ([879a256](https://github.com/seemopz/hyperhq/commit/879a25622b7d8933062cbdcbb2c95341e3484ead))
* **worker:** refuse sandbox off unless dev = true ([1f9db74](https://github.com/seemopz/hyperhq/commit/1f9db74cb62bac27b79aee2ee5fb9cf7b66957e4))
* **worker:** systemd watchdog pinged by the scheduler tick ([19e0ffa](https://github.com/seemopz/hyperhq/commit/19e0ffa1a0ae0f2d270e05ae3886e02e1a57bac5))


### Bug Fixes

* **admin:** update rollback message shows the health problems ([#16](https://github.com/seemopz/hyperhq/issues/16)) ([f437236](https://github.com/seemopz/hyperhq/commit/f437236c0575708de69e0b0b398973a5a6be7c81))
* **agents:** let a newer comment win over the description and explain a gated done ([#75](https://github.com/seemopz/hyperhq/issues/75)) ([27cbcc1](https://github.com/seemopz/hyperhq/commit/27cbcc1cbe46fcd7fc795ce95ed4a5711660a163))
* **auth:** relink re-marked accounts, clear the missing mark when turned local ([e38785f](https://github.com/seemopz/hyperhq/commit/e38785f54a8fef2f06677da4d6f7b86d093db304))
* **authz:** keep members when LDAP maps no groups ([35d61f5](https://github.com/seemopz/hyperhq/commit/35d61f56c4ee7b65489fd21897651e3d0c87207e))
* **briefing:** brief agents woken by a decision or after a restart ([#52](https://github.com/seemopz/hyperhq/issues/52)) ([5ff78e5](https://github.com/seemopz/hyperhq/commit/5ff78e54c4ac9672b7ebc10a18f26a2e47913eff))
* **briefing:** tell every run who the agent is and that its final message is the report ([#64](https://github.com/seemopz/hyperhq/issues/64)) ([dedc67d](https://github.com/seemopz/hyperhq/commit/dedc67df6ff6def6af9e3bd47153682c8689400b))
* **chat:** tell a chat agent who it is at the top of its first message ([#67](https://github.com/seemopz/hyperhq/issues/67)) ([113f7d0](https://github.com/seemopz/hyperhq/commit/113f7d085dfc842ba42d8d7e4baa850a8bfe1aa1))
* **comments:** wake only the mentioned agents when a person addresses others ([#65](https://github.com/seemopz/hyperhq/issues/65)) ([c4de1b8](https://github.com/seemopz/hyperhq/commit/c4de1b8422bb22bc34a5b33ce6763f527f88e880))
* **credentials:** skip a refused credential and rerun on the next one ([#78](https://github.com/seemopz/hyperhq/issues/78)) ([a2b0dcd](https://github.com/seemopz/hyperhq/commit/a2b0dcd25725c65bb583748dc6233ecd7fb6adf4))
* **dev:** dev stack starts from a long path, clear error for a too-long socket path ([#26](https://github.com/seemopz/hyperhq/issues/26)) ([a89373c](https://github.com/seemopz/hyperhq/commit/a89373c6a4501a3550b70c0e5887144f8c233044))
* **front:** say an unknown service key is unknown ([#70](https://github.com/seemopz/hyperhq/issues/70)) ([c7bee03](https://github.com/seemopz/hyperhq/commit/c7bee03abe8f33207035727d0e9aa709c24fe02d))
* **front:** start-time configuration errors exit 78 and are not restarted ([#38](https://github.com/seemopz/hyperhq/issues/38)) ([7971265](https://github.com/seemopz/hyperhq/commit/797126585c32838ae194d761b2dad9d72e74326c))
* **grants:** an ungranted secret raises an inbox notice ([#25](https://github.com/seemopz/hyperhq/issues/25)) ([ce67994](https://github.com/seemopz/hyperhq/commit/ce6799487828773160d0abe051a9e4e0f538d6d8))
* **grants:** the grants list asks the central visible check ([#27](https://github.com/seemopz/hyperhq/issues/27)) ([a6fa88e](https://github.com/seemopz/hyperhq/commit/a6fa88e206ad424030e2caab0afe4f7fd080e06c))
* **inbox:** name the refused credential and clear auth and budget notices once their cause is gone ([#53](https://github.com/seemopz/hyperhq/issues/53)) ([5d066ac](https://github.com/seemopz/hyperhq/commit/5d066ac25d711d6b9e4d70d168284abcc54bf43e))
* **ldap:** only touch directory accounts, guard on linked ids, page the search ([992cca7](https://github.com/seemopz/hyperhq/commit/992cca7298063420e1428c116f82f731c7b81e2e))
* **mcp:** show title, status and assignee of a task's sub-tasks and dependencies in get_task ([#62](https://github.com/seemopz/hyperhq/issues/62)) ([025c020](https://github.com/seemopz/hyperhq/commit/025c0207360eff8ebae1d50a0aa6ac78a38691ac))
* **notify:** use implicit TLS for SMTP on port 465 ([#55](https://github.com/seemopz/hyperhq/issues/55)) ([0f5f2ec](https://github.com/seemopz/hyperhq/commit/0f5f2ec0fcd138af22240a12b90f245352fcd2de))
* **review:** send a review that ended without a verdict to a person ([#74](https://github.com/seemopz/hyperhq/issues/74)) ([21f52d7](https://github.com/seemopz/hyperhq/commit/21f52d7968659d0b9c87b299d9e83159562664a6))
* **review:** wake a reviewer whose question a person answered, on the blocked task ([#68](https://github.com/seemopz/hyperhq/issues/68)) ([d34d7c7](https://github.com/seemopz/hyperhq/commit/d34d7c7eb7675666bdfa0ba84ea1c066d2cd2dcd))
* **routines:** answer 429 when a webhook fires again within a minute ([#63](https://github.com/seemopz/hyperhq/issues/63)) ([22e2aaf](https://github.com/seemopz/hyperhq/commit/22e2aafeb3a523017e23141a4e1eb7be99e50644))
* **routines:** send Retry-After with the webhook's 429 ([#79](https://github.com/seemopz/hyperhq/issues/79)) ([edf07e1](https://github.com/seemopz/hyperhq/commit/edf07e1b070b5393c7c9159a99ee38380fbbb5e7))
* **runs:** allow HyperHQ's own MCP tools in every run's settings ([#71](https://github.com/seemopz/hyperhq/issues/71)) ([67f61a3](https://github.com/seemopz/hyperhq/commit/67f61a3aa448666d9f9f0ed096baa6303a4f7e60))
* **runs:** block the task when a person stops its run ([#66](https://github.com/seemopz/hyperhq/issues/66)) ([65a459c](https://github.com/seemopz/hyperhq/commit/65a459c93f5eb4d0711c0694249d8d4f0aeed23a))
* **runs:** end a run stopped by a reassign as stopped, not with its lingering result ([#58](https://github.com/seemopz/hyperhq/issues/58)) ([0113d65](https://github.com/seemopz/hyperhq/commit/0113d65c0ea348b23b0c5ae3c055716bc5ceca55))
* **runs:** wake the agent whose question was answered and tell it so ([#61](https://github.com/seemopz/hyperhq/issues/61)) ([0d5e7dd](https://github.com/seemopz/hyperhq/commit/0d5e7dd9be3eb7510e296fcf834af8745e8f8772))
* **runs:** wake the assignee with a mentioned agent's report and brief comment wakes ([#72](https://github.com/seemopz/hyperhq/issues/72)) ([046b638](https://github.com/seemopz/hyperhq/commit/046b6381e7deb486c9f644f211fdf780f548f8d2))
* **sandbox:** bind /etc/alternatives so Debian tool links resolve in runs ([#51](https://github.com/seemopz/hyperhq/issues/51)) ([27d7741](https://github.com/seemopz/hyperhq/commit/27d77417f0b0a81e27af103ee9c5f22387260da4))
* **sandbox:** check the CLI path bwrap really runs, symlink target included ([#20](https://github.com/seemopz/hyperhq/issues/20)) ([cdff42c](https://github.com/seemopz/hyperhq/commit/cdff42c7fdaefcf54e4100f4e92d1942f7b3fff5))
* **sandbox:** mount connector programs only as files, never a parent of the data dir ([34a5c42](https://github.com/seemopz/hyperhq/commit/34a5c425ed561da85dff1c04797b0cb915b88424))
* **sandbox:** never mount a path that contains the company's data ([d5bb717](https://github.com/seemopz/hyperhq/commit/d5bb7171c83508edbfa5bec6a12e77dbaa6f636e))
* **sandbox:** reject system data dirs, clear error for a filtered CLI dir ([#15](https://github.com/seemopz/hyperhq/issues/15)) ([8851b5e](https://github.com/seemopz/hyperhq/commit/8851b5e9685a8798a3c0e472c62b9a0ef6f102c5))
* **setup:** drop multi-company leftovers from messages and install.sh ([#24](https://github.com/seemopz/hyperhq/issues/24)) ([56ed25d](https://github.com/seemopz/hyperhq/commit/56ed25db2114e336bd26eccb44ac33a312db2a8e))
* **setup:** remove the company group in the cleanup hint ([5b2864f](https://github.com/seemopz/hyperhq/commit/5b2864f1bbf3d0b6fd89fa8af7cbca305b4e5bfd))
* **setup:** the wizard refuses sandbox off without dev, before asking ([81913bf](https://github.com/seemopz/hyperhq/commit/81913bf56c8e8302821ddf4bda60e5a3e1848c3b))
* **tasks:** a new task lands in the project's or assignee's department ([#30](https://github.com/seemopz/hyperhq/issues/30)) ([2821856](https://github.com/seemopz/hyperhq/commit/282185666a4026c0fddf8f130823c109adcda69f))
* **tasks:** a task does not hang in progress after its run succeeded ([#34](https://github.com/seemopz/hyperhq/issues/34)) ([145cd92](https://github.com/seemopz/hyperhq/commit/145cd9217865400a7eb6e96941a6f4bd69cde829))
* **tasks:** an agent closing its own task keeps its run, so the report reaches the thread ([#39](https://github.com/seemopz/hyperhq/issues/39)) ([c781a6f](https://github.com/seemopz/hyperhq/commit/c781a6f3488f115d56e10b3606d5a894e22598d8))
* **tests:** mirror company data layout in api test fixture ([bc854ea](https://github.com/seemopz/hyperhq/commit/bc854eaff079b4a80002441754771e3154ef29f2))
* **triage:** let agent leads hand over inbox tasks without stalling them ([#57](https://github.com/seemopz/hyperhq/issues/57)) ([438b3d6](https://github.com/seemopz/hyperhq/commit/438b3d6b43581ce9a3bfee6fce3252b5c25190ad))
* **web:** correct misleading hints and count model-less runs on the costs page ([#60](https://github.com/seemopz/hyperhq/issues/60)) ([f911e81](https://github.com/seemopz/hyperhq/commit/f911e8107632ffcc02ecccd00d1ec685f5618f1d))
* **web:** show a shell state for /me errors, Owner-only text for System; fix(front) 401 for bearer before setup ([1cbcd7f](https://github.com/seemopz/hyperhq/commit/1cbcd7f5b5e4c72cf60070694c40936330ec79fa))
* **worker:** configuration errors at start exit 78 and are not restarted ([#36](https://github.com/seemopz/hyperhq/issues/36)) ([50ed178](https://github.com/seemopz/hyperhq/commit/50ed178a88eff60a9ba06408f9a4ed165ddad243))
* **worker:** Type=notify, READY after recovery, tick checked against the watchdog ([#17](https://github.com/seemopz/hyperhq/issues/17)) ([3539dab](https://github.com/seemopz/hyperhq/commit/3539dabc60c2a7de7c52b5c84a6e7c6e07cd215f))


### Code Refactoring

* **credentials:** drop the instance billing account ([#44](https://github.com/seemopz/hyperhq/issues/44)) ([09a7320](https://github.com/seemopz/hyperhq/commit/09a73200fa97bf12560b41c80511c38e6fb9dc14))
* **workspace:** rename GuildHQ to HyperHQ ([e99dcee](https://github.com/seemopz/hyperhq/commit/e99dcee9bd6248da165e8dc97710ba716018357d))
