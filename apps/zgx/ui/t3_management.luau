local ds = require("@ds")
local Palette = require("@ds/command_palette")
local prefs = require("@app/screens/settings/prefs")

local function setting(label: string, control: Node): Node
	return ui.row {
		w_full = true, items = "center", gap = "$space.4",
		ui.div { grow = 1, ds.Text { label } }, control,
	}
end

return function(ctx: any)
	local settings = ui.state("t3_settings", false)
	local rename = ui.state("t3_rename_project", false)
	local name = ui.state("t3_project_name", "")
	local renaming = ui.state("t3_renaming_chat", nil :: string?)
	local archive = ui.state("t3_archive", false)
	local choose = ui.state("t3_project_model", false)
	local failed = ui.state("t3_management_failed", false)
	local error_text = ui.state("t3_management_error", "")
	local pending = ui.state("t3_pending_project", nil :: string?)
	local target = ui.state("t3_editing_project", "")
	local compact = ui.persist("sidebar_compact", true)

	local function problem(reason: any)
		error_text:set(tostring(reason))
		failed:set(true)
	end
	local function call(action: any, done: ((any) -> ())?)
		ui.call("t3.command", action):after(function(result: any)
			if done then done(result) end
		end, problem)
	end

	-- A command receipt can precede the updated shell snapshot.
	ui.effect(function()
		local id = pending:get()
		if id and ctx.index:get().projects[id] then
			pending:set(nil)
			ctx.new_chat(id)
		end
	end)
	local function add()
		ui.call("t3.folder"):after(function(path: string?)
			if not path then return end
			call({ op = "addproject", path = path }, function(result) pending:set(result.id) end)
		end, problem)
	end
	local function archive_chat(id: string)
		call({ op = "archive", thread = id, archived = true }, function()
			if ctx.selected:peek() == id then ctx.new_chat(nil) end
		end)
	end
	local function rename_chat(id: string, title: string)
		call({ op = "rename", thread = id, title = title })
	end
	local function chat_menu(id: string): { any }
		return {
			{ label = "Rename chat", icon = "pen", on_select = function() renaming:set(id) end },
			{ label = "Archive chat", icon = "archive-minimalistic", on_select = function() archive_chat(id) end },
		}
	end
	local function project_menu(id: string): { any }?
		local p = ctx.index:peek().projects[id]
		if not p then return nil end
		return {
			{ label = "New chat", icon = "pen-new-square", on_select = function() ctx.new_chat(id) end },
			{ label = "Rename project", icon = "pen", on_select = function()
				target:set(id)
				name:set(p.name)
				rename:set(true)
			end },
			{ label = "Default model…", on_select = function() target:set(id); choose:set(true) end },
			{ separator = true },
			{ label = "Archive project", icon = "archive-minimalistic", confirm = "Archive project and hide its chats?",
				on_select = function()
					call({ op = "archiveproject", project = id, archived = true }, function()
						if ctx.project:peek() == id then ctx.new_chat(nil) end
					end)
				end },
		}
	end
	local function models(): { any }
		local id = target:get()
		local p = ctx.index:get().projects[id]
		local preferred = p and p.model
		local list: { any } = {
			{ id = "clear", label = "Use recent model", section = "New chats",
				checked = function() return not preferred end,
				run = function() call({ op = "projectmodel", project = id }) end },
		}
		for _, model in ctx.models() do
			table.insert(list, { id = model.value, label = model.label, section = model.harness,
				checked = function() return preferred ~= nil and preferred.instanceId == model.harness and preferred.model == model.slug end,
				run = function()
					call({ op = "projectmodel", project = id, model = { instanceId = model.harness, model = model.slug } })
				end })
		end
		return list
	end
	local restored: { any } = {}
	local function archived()
		ui.call("t3.command", { op = "archived" }):after(function(result: any)
			local list, projects = {}, {}
			for _, p in ctx.projects:peek() or {} do
				projects[p.id] = p
				if p.archived then
					table.insert(list, { id = p.id, label = p.name, section = "Projects", hint = "Restore", icon = "folder",
						run = function()
							call({ op = "archiveproject", project = p.id, archived = false }, function() pending:set(p.id) end)
						end })
				end
			end
			for _, t in result.chats do
				local p = projects[t.project]
				if p and not p.archived then
					table.insert(list, { id = t.id, label = t.title, section = p.name, hint = "Restore",
						run = function()
							call({ op = "archive", thread = t.id, archived = false }, function() ctx.selected:set(t.id) end)
						end })
				end
			end
			restored = list
			archive:set(true)
		end, function(reason) archive:set(false); problem(reason) end)
	end

	local function providers(): string
		local catalog = ctx.catalog:get()
		local rows = {}
		for _, p in (catalog and catalog.providers) or {} do
			table.insert(rows, `{p.label} · {p.status}`)
		end
		return if #rows == 0 then "No providers available" else table.concat(rows, "\n")
	end
	local width = prefs.CONVERSATION_WIDTH
	local function preferences(): Node
		return ui.column {
			w_full = true, gap = "$space.4",
			setting("Send with", ds.Dropdown { value = prefs.send_with, items = prefs.SEND_WITH, label = "Send with" }),
			setting("Compact sidebar", ds.Switch { value = compact, label = "Compact sidebar" }),
			setting("Text size", ds.Slider { value = ds.look.text_size, min = 12, max = 16, step = 1, w = 156, label = "Text size" }),
			setting("Conversation width", ds.Slider { value = prefs.conversation_width, min = width.min, max = width.max,
				step = width.step, w = 156, label = "Conversation width" }),
			ds.Text { "T3 providers", style = "caption", tone = "secondary" },
			ui.text { providers, literal = true, w_full = true, wrap = true, color = "$text.secondary" },
		}
	end

	return {
		add = add, settings = function() settings:set(true) end, archive = archived,
		compact = compact, renaming = renaming, rename_chat = rename_chat, archive_chat = archive_chat,
		chat_menu = chat_menu, project_menu = project_menu,
		dialogs = {
			ds.Dialog { open = settings, title = "Settings", size = "md", cancel = false, build = preferences,
				confirm = { label = "Done" } },
			ds.Dialog { open = rename, title = "Rename project",
				confirm = { label = "Save", disabled = function() return not string.find(name:get(), "%S") end,
					on_click = function() call({ op = "renameproject", project = target:peek(), title = name:peek() }) end },
				build = function()
					return ds.TextField { value = name, name = "Project name", select_on_focus = true, autofocus = true, w_full = true }
				end },
			ds.Dialog { open = failed, title = "Couldn’t update T3", body = function() return error_text:get() end,
				cancel = false, confirm = { label = "Close" } },
			Palette { open = choose, root = { id = "project-model", title = "Default model for new chats", items = models } },
			Palette { open = archive, root = { id = "archive", title = "Restore from archive", placeholder = "Search archived projects and chats…",
				items = function() return restored end, empty = { title = "Nothing archived" } } },
		},
	}
end
