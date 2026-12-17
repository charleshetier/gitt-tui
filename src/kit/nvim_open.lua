-- Ouvre un fichier dans le Neovim qui héberge l'outil. C'est une expression,
-- évaluée par `luaeval` avec `_A = { chemin, ligne, onglet }` : la ligne se
-- compte de 1 et vaut 0 quand on n'en vise aucune, l'onglet vaut 1 ou 0.
-- Les chaînes s'écrivent entre guillemets doubles : l'apostrophe ferme
-- l'expression côté Vim.
(function(args)
  local path, line, tab = args[1], args[2], args[3] == 1
  local api = vim.api

  -- Masque le terminal de l'outil sans l'arrêter. Snacks sait le faire pour
  -- les siens, et les retrouve au prochain appel du même raccourci.
  local function hide(win, buf)
    local snacks = package.loaded["snacks"]
    local done = snacks ~= nil and pcall(function()
      for _, term in pairs(snacks.terminal.list()) do
        if term.buf == buf then
          term:hide()
          return
        end
      end
      error("not a terminal of snacks")
    end)
    if done then
      return
    end
    if api.nvim_win_get_config(win).relative ~= "" then
      pcall(api.nvim_win_hide, win)
    else
      vim.cmd("wincmd p")
    end
  end

  -- Une fenêtre où un fichier a sa place : ni flottante, ni un explorateur,
  -- ni un autre terminal.
  local function plain(win)
    return api.nvim_win_get_config(win).relative == "" and vim.bo[api.nvim_win_get_buf(win)].buftype == ""
  end

  -- La suite attend la réponse : celui qui la demande est l'outil lui-même,
  -- et son terminal ne doit pas disparaître sous lui.
  vim.schedule(function()
    if tab then
      vim.cmd("tabedit " .. vim.fn.fnameescape(path))
    else
      local win = api.nvim_get_current_win()
      local buf = api.nvim_win_get_buf(win)
      if vim.bo[buf].buftype == "terminal" then
        hide(win, buf)
      end
      if not plain(api.nvim_get_current_win()) then
        for _, other in ipairs(api.nvim_tabpage_list_wins(0)) do
          if plain(other) then
            api.nvim_set_current_win(other)
            break
          end
        end
      end
      vim.cmd("edit " .. vim.fn.fnameescape(path))
    end
    if line > 0 then
      api.nvim_win_set_cursor(0, { math.min(line, api.nvim_buf_line_count(0)), 0 })
      vim.cmd("normal! zz")
    end
  end)
  return 1
end)(_A)
