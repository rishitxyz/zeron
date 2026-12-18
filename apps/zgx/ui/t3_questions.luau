-- Keep the ordinary message, each question and each request in separate drafts.
return function(current: () -> any, draft: State<string>, busy: State<boolean>)
	local chosen = ui.state("t3_chosen", {} :: { [string]: boolean })
	local page = ui.state("t3_question_page", { key = "", at = 1 })
	local selections: { [string]: { [string]: boolean } } = {}
	local function key(chat: any, at: number): string
		return `answer:{chat.id}:{chat.input.requestId}:{at}`
	end
	local question = ui.computed(function(): any
		local c = current()
		if not c or not c.input then return nil end
		local pages = c.input.questions
		local pos = page:get()
		local at = if pos.key == key(c, 1) and pages[pos.at] then pos.at else 1
		local q = pages[at]
		if not q then return nil end
		local options = {}
		for _, o in q.options do
			table.insert(options, { value = o.value or o.label, label = o.label, detail = o.description })
		end
		local required = q.multiSelect and q.required and q.minSelections ~= nil
		local hint = if required then ` · Select at least {q.minSelections}` elseif q.required == false then " · Optional" else ""
		return { key = key(c, at), header = q.header .. hint, text = q.question, options = options, multi = q.multiSelect,
			page = at, pages = #pages, raw = q, choices_only = required or q.allowCustomAnswer == false }
	end)

	-- Typing a custom answer supersedes a previously selected option.
	ui.effect(function()
		local q = question:get()
		if q and not q.choices_only and string.find(draft:get(), "%S") and next(chosen:peek()) then
			chosen:set({})
		end
	end)

	local function pick(value: string)
		local q = question:peek()
		if not q or busy:peek() then return end
		local list = if q.multi then table.clone(chosen:peek()) else {}
		if not chosen:peek()[value] then list[value] = true else list[value] = nil end
		draft:set("")
		chosen:set(list)
	end

	local function resolve(q: any, text: string, selected: { [string]: boolean }): (boolean, any)
		local custom = if q.initialAnswer ~= nil then text else string.match(text, "^%s*(.-)%s*$") or ""
		local minimum = q.multiSelect and q.required and q.minSelections ~= nil
		if custom ~= "" and q.allowCustomAnswer ~= false and not minimum then return true, custom end
		local values = {}
		for _, o in q.options do
			local v = o.value or o.label
			if selected[v] then table.insert(values, v) end
		end
		if q.multiSelect then
			if #values == 0 then return not q.required, {} end
			return #values >= (q.minSelections or 1), values
		end
		if #values > 0 then return true, values[1] end
		if q.initialAnswer ~= nil or (#q.options == 0 and q.required == false) then return true, "" end
		return q.required == false, nil
	end

	local function ready(): boolean
		local q = question:get()
		if not q or busy:get() then return false end
		local valid = resolve(q.raw, draft:get(), chosen:get())
		return valid
	end
	local function back()
		local c, q = current(), question:peek()
		if q and q.page > 1 and not busy:peek() then page:set({ key = key(c, 1), at = q.page - 1 }) end
	end
	local function answer(drafts: { [string]: string }, submit: (any) -> ())
		if not ready() then return end
		local c, q = current(), question:peek()
		if q.page < q.pages then
			page:set({ key = key(c, 1), at = q.page + 1 })
			return
		end
		local answers = ui.object()
		for i, item in c.input.questions do
			local k = key(c, i)
			local valid, value = resolve(item, if i == q.page then draft:peek() else drafts[k] or "",
				if i == q.page then chosen:peek() else selections[k] or {})
			if not valid then page:set({ key = key(c, 1), at = i }); return end
			answers[item.id] = value
		end
		submit({ op = "answer", thread = c.id, request = c.input.requestId, answers = answers })
	end
	local function switch(previous: string?, next_key: string)
		if previous and string.sub(previous, 1, 7) == "answer:" then selections[previous] = chosen:peek() end
		chosen:set(selections[next_key] or {})
	end
	return { question = question, chosen = chosen, switch = switch, pick = pick, answer = answer, back = back, ready = ready }
end
