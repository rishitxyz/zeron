-- Zeron's native desktop controls on the local T3 environment.
ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
require("@app/screens/language")
local Transcript = require("@ds/transcript")
local Palette = require("@ds/command_palette")
local material = require("@ds/material")
local motion = require("@ds/motion")
local Placement = require("@app/screens/chat/composer_place")
local Dock = require("@app/screens/chat/dock")
local prefs = require("@app/screens/settings/prefs")
local fit = require("@app/screens/shell/fit_policy")

local connection = ui.shared("t3.connection", nil :: any)
local projects = ui.shared("t3.projects", nil :: any)
local catalog = ui.shared("t3.catalog", nil :: any)
local chat = ui.shared("t3.chat", nil :: any)
local messages = ui.shared("t3.messages", {} :: { Transcript.Message })
local selected = ui.state("t3_selected", nil :: string?)
local project = ui.state("t3_project", nil :: string?)
local model = ui.state("t3_model", nil :: string?)
local draft = ui.state("t3_draft", "")
local collapsed = ui.persist("shell_collapsed", false)
local search = ui.state("t3_search", false)
local busy = ui.state("t3_busy", false)
local focus = ui.state("t3_focus", 0)
local open_model = ui.state("t3_open_model", 0)
local notice = ui.state("t3_notice", nil :: any)
local drafts: { [string]: string } = {}

local function home(): boolean
	return selected:get() == nil
end
local function refresh()
	ui.invoke("t3.refresh")
end
local function new_chat(id: string?)
	if id then project:set(id) end
	selected:set(nil)
	focus:add(1)
end
local function search_chats()
	search:set(true)
end

local index = ui.computed(function(): any
	local result: any = { threads = {}, projects = {}, choices = {} }
	for _, p in projects:get() or {} do
		result.projects[p.id] = p
		table.insert(result.choices, { value = p.id, label = p.name, description = p.path, plain = true })
		if p.here or not result.first then result.first = p.id end
		for _, t in p.sessions do
			result.threads[t.id] = { project = p.id, row = t }
		end
	end
	return result
end)
local function row(): any
	local found = index:get().threads[selected:get() or ""]
	return if found then found.row else nil
end
local function current(): any
	local c = chat:get()
	return if c and c.id == selected:get() then c else nil
end
local function models(): { any }
	local c = catalog:get()
	return if c then c.models else {}
end
local function model_key(m: any): string?
	return if m then `{m.instanceId}/{m.model}` else nil
end
local function choice(): any
	local key = model:get()
	for _, m in models() do
		if key == m.value then return { instanceId = m.harness, model = m.slug } end
	end
	local c = current()
	return if c and model_key(c.model) == key then c.model else nil
end
ui.effect(function()
	local data = index:get()
	local id = selected:get()
	local active = if id then data.threads[id] else nil
	if active then
		project:set(active.project)
	elseif not id and not data.projects[project:peek() or ""] then
		project:set(data.first)
	end
end)

local history = ui.state("t3_history", { "" })
local position = ui.state("t3_position", 1)
local function travel(step: number)
	local dest = position:peek() + step
	local id = history:peek()[dest]
	if id then
		position:set(dest)
		selected:set(if id == "" then nil else id)
	end
end
local function draft_key(): string
	return selected:get() or `new:{project:get() or ""}`
end
local previous: string? = nil
ui.effect(function()
	local key = draft_key()
	if previous == key then return end
	if previous then drafts[previous] = draft:peek() end
	previous = key
	draft:set(drafts[key] or "")
	notice:set(nil)
	local id = selected:peek()
	local at = position:peek()
	if history:peek()[at] ~= (id or "") then
		local list = { table.unpack(history:peek(), 1, at) }
		table.insert(list, id or "")
		history:set(list)
		position:set(at + 1)
	end
	ui.invoke("t3.open", id or "")
end)

-- Only initialise the picker on navigation. A sidebar update must not undo a choice.
local picked_for: string? = nil
local picked_model: string? = nil
ui.effect(function()
	local key = draft_key()
	local c = current()
	local options = models()
	if key == picked_for and (not home() or choice() ~= nil) then
		if c and c.model and model_key(c.model) ~= picked_model then
			if model:peek() == picked_model then model:set(model_key(c.model)) end
			picked_model = model_key(c.model)
		end
		return
	end
	if not home() then
		if not c or not c.model then return end
		model:set(model_key(c.model))
	else
		local p = index:get().projects[project:get() or ""]
		if not p or #options == 0 then return end
		local preferred = model_key(p.model or (p.sessions[1] and p.sessions[1].model))
		local fallback = options[1]
		for _, m in options do
			if m.value == preferred then fallback = m; break end
			if m.default and not fallback.default then fallback = m end
		end
		model:set(fallback.value)
	end
	picked_for = key
	picked_model = model:peek()
end)

local function disabled(): boolean
	local conn = connection:get()
	local c = current()
	return busy:get() or not conn or not conn.ready or not choice()
		or (if home() then not index:get().projects[project:get() or ""] else not c or c.error ~= nil or c.approval ~= nil)
end
local function problem(reason: string)
	notice:set({ tone = "danger", text = reason, dismissable = true })
end
local function submit(request: any)
	local key = draft_key()
	busy:set(true)
	notice:set(nil)
	local function failed(reason: any)
		busy:set(false)
		local here = draft_key() == key
		if request.text then
			local kept = if here then draft:peek() else drafts[key] or ""
			local restored = request.text .. (if kept == "" then "" else "\n" .. kept)
			if here then draft:set(restored) else drafts[key] = restored end
		end
		problem(tostring(reason))
	end
	ui.call("t3.command", request):after(function(reply: any)
		busy:set(false)
		if request.op == "send" and not request.thread then
			local here = draft_key() == key
			if reply.error then drafts[reply.id] = request.text end
			if here then selected:set(reply.id) end
			if reply.error then ui.after(0, function() problem(reply.error) end) end
		elseif request.queue and draft_key() == key then
			notice:set({ tone = "info", text = "Queued in T3", dismissable = true })
			ui.after(2500, function()
				local n = notice:peek()
				if n and n.text == "Queued in T3" then notice:set(nil) end
			end)
		end
	end, failed)
end
local function send(text: string)
	local c = current()
	submit({ op = "send", project = project:peek(), thread = selected:peek(),
		text = text, model = choice(), queue = c ~= nil and c.run ~= nil })
end
local function stop()
	local c = current()
	if c and c.run and not busy:peek() then
		submit({ op = "stop", thread = c.id, run = c.run })
	end
end
local function respond(allow: boolean)
	local c = current()
	if c and c.approval and not busy:peek() then
		submit({ op = "respond", thread = c.id, request = c.approval.id, accept = allow })
	end
end

local function items(): { any }
	local list = {}
	for _, p in projects:get() or {} do
		for _, t in p.sessions do
			table.insert(list, {
				id = t.id, label = t.title, section = "Sessions",
				session = { project = p.name, time = t.time, branch = t.branch, status = t.status },
				run = function() selected:set(t.id) end,
			})
		end
	end
	return list
end
local function command(id: string, title: string, key: string, run: () -> ())
	ui.command { id = id, title = title, key = key, menu = "View", run = run }
end
command("t3.new", "New chat", "cmd+n", function() new_chat(nil) end)
command("t3.search", "Search chats", "cmd+k", search_chats)
command("t3.sidebar", "Toggle sidebar", "cmd+b", function() collapsed:set(not collapsed:peek()) end)
command("t3.focus", "Focus composer", "cmd+l", function() focus:add(1) end)
command("t3.model", "Choose model", "cmd+/", function() open_model:add(1) end)

local sidebar = ds.Sidebar {
	compact = ui.persist("sidebar_compact", true),
	organize = ui.persist("sidebar_organize", { "project" }),
	width = ui.persist("sidebar_width", fit.SIDEBAR_DEFAULT),
	default_width = fit.SIDEBAR_DEFAULT,
	collapsed = collapsed, card = true, top = ds.TitleBar.bar_height,
	selected = selected, projects = function() return projects:get() or {} end,
	on_new = new_chat, on_search = search_chats,
	loading = function() return not projects:get() end,
}
local page = ui.ref()
local height = ui.state("t3_dock_height", Dock.REST)
local rest = ui.state("t3_dock_rest", Dock.REST)
local room = Dock.room(function() return height:get() end)
local offset = ui.state("t3_offset", Transcript.PAST_END)
local function width(): number
	return prefs.conversation_width:get()
end
local run = ui.computed(function()
	local c = current()
	return c ~= nil and c.run ~= nil
end)
local approval = ui.computed(function()
	local c = current()
	return if c then c.approval else nil
end)
local banner = ui.computed(function(): any
	local c = current()
	local t = row()
	if notice:get() then return notice:get() end
	if c and c.error then return { tone = "danger", text = c.error, action = "Retry" } end
	if c and c.pending and not c.approval then return { tone = "info", text = "Answer the pending question in T3 Code." } end
	if c and c.failed then return { tone = "danger", text = (t and t.error) or "The last run failed." } end
	if home() and #models() == 0 then return { tone = "warning", text = "Set up a provider in T3 Code.", action = "Refresh" } end
	return nil
end)

local composer = ds.Composer {
	value = draft, text_only = true, placeholder = "Ask anything", draft_key = draft_key,
	expanded = home, menus_below = home, focus = focus, open_model = open_model,
	model = model, model_label = function() local c = current(); return if c and c.model then c.model.model else nil end,
	models = models, harnesses = function() local c = catalog:get(); return if c then c.harnesses else {} end,
	effort = ui.state("t3_effort", nil :: string?),
	project = project, projects = function() return index:get().choices end, project_only = true,
	branch = ui.state("t3_branch", "Local" :: string?), branches = {},
	branch_fixed = function(): any
		if home() then return nil end
		local p = index:get().projects[project:get() or ""]
		local t = row()
		return { name = (t and t.branch) or "Local", project = if p then p.name else nil, worktree = t ~= nil and t.worktree == true }
	end,
	disabled = disabled, running = run, on_send = send, on_stop = stop,
	approval = approval, can_always = false,
	on_approve = function() respond(true) end, on_deny = function() respond(false) end,
	notice = banner, on_notice_action = refresh, on_dismiss_notice = function() notice:set(nil) end,
	drop_overlay = false, send_with = function() return prefs.send_with:get() end,
	on_sizes = function(sizes)
		height:set(sizes.presented)
		rest:set(sizes.rest)
	end,
}

local function status(): string?
	local conn = connection:get()
	if not conn or conn.connecting then return "Connecting to T3…" end
	if conn.error then return "Couldn’t connect to T3" end
	if #index:get().choices == 0 then return "Add a project in T3 Code" end
	return nil
end
local function show_chat(): boolean
	local c = current()
	return c ~= nil and c.error == nil
end
local frosted = ui.computed(function(): number
	return if material.see_through() then 1 else 0
end)
local mode_labels: { [string]: string } = {
	["approval-required"] = "Approval required", ["auto-accept-edits"] = "Auto-accept edits",
	["auto"] = "Auto", ["full-access"] = "Full access",
}
return ui.column {
	id = "shell", theme = function() return ds.look.window_theme() end,
	w_full = true, h_full = true, relative = true,
	bg = ui.tween(frosted, { from = "$zeron.window", to = "$background", duration = 320, ease = "outQuad" }),
	ui.row {
		w_full = true, grow = 1, min_h = 0, px = ui.raw(5, "Zeron window edge"), gap = "$zeron.inset.gap",
		sidebar,
		ui.column {
			id = "shell-page", ref = page, grow = 1, min_w = 0, relative = true,
			mt = function() return ui.raw(ds.TitleBar.bar_height(), "title strip") end,
			mb = ui.raw(5, "Zeron window edge"), overflow = "hidden",
			rounded = "$zeron.inset.radius", bg = "$zeron.inset.bg", border = 1, border_color = "$zeron.inset.edge",
			ui.show(show_chat, ui.column {
				w_full = true, grow = 1, min_h = 0, pb = Dock.page_pad(),
				ui.component(Transcript.Transcript) { messages = messages, session = selected, offset = offset,
					foot = room.foot, measure = function() return width() + 24 end },
			}),
			ui.presence(status, function(title: string)
				return ds.EmptyState {
					title = title, body = function() local c = connection:get(); return (c and c.error) or "" end,
					action = if connection:peek() and not connection:peek().connecting then { label = "Refresh", on_click = refresh } else nil,
				}
			end, { absolute = true, left = 0, top = 0, bottom = 0, right = 0, items = "center", justify = "center", pointer_events = function() return if status() then "auto" else "none" end }),
			ui.row {
				id = "chat-composer-dock", absolute = true, left = 0, right = 0, bottom = Dock.GAP,
				hidden = function() return status() ~= nil end, px = Dock.SIDES, justify = "center",
				y = motion.tween(ui.computed(function()
					if not home() then return 0 end
					return Placement.dock_offset(page.height or 0, rest:get(), height:get(), Dock.GAP, Dock.hero_offset())
				end), { duration = 260, ease = "out(3)" }),
				ui.div { id = "chat-composer", w_full = true, max_w = width, composer },
			},
		},
	},
	ui.div {
		absolute = true, left = 0, right = 0, top = 0, pointer_events = "none",
		ds.TitleBar {
			collapsed = collapsed, lights = true,
			can_back = function() return position:get() > 1 end,
			can_forward = function() return position:get() < #history:get() end,
			on_back = function() travel(-1) end, on_forward = function() travel(1) end,
			actions = ui.row {
				items = "center", gap = "$space.2",
				ds.Text { function()
					local t = row()
					return if t then `T3 · {mode_labels[t.mode] or t.mode}` else "T3 Code"
				end, style = "caption", tone = "secondary" },
				ds.IconButton { icon = "refresh", label = "Refresh T3", tone = "bar", on_click = refresh },
			},
		},
	},
	Palette { open = search, root = { id = "t3", title = "Search chats", placeholder = "Search chats…", items = items } },
}
