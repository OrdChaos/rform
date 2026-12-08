(function () {
  // 1. Mobile sidebar drawer
  const navToggle = document.getElementById('nav-toggle');
  const navBackdrop = document.getElementById('nav-backdrop');
  function closeNav() {
    document.body.classList.remove('nav-open');
    if (navToggle) navToggle.setAttribute('aria-expanded', 'false');
  }
  if (navToggle) {
    navToggle.addEventListener('click', () => {
      const open = document.body.classList.toggle('nav-open');
      navToggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    });
  }
  if (navBackdrop) {
    navBackdrop.addEventListener('click', closeNav);
  }
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && document.body.classList.contains('nav-open')) {
      closeNav();
    }
  });

  // 2. Format UTC ISO timestamps into readable local date/time
  document.querySelectorAll('time[data-local-time]').forEach((el) => {
    const raw = el.getAttribute('datetime');
    if (!raw) return;
    const date = new Date(raw);
    if (Number.isNaN(date.getTime())) return;
    const pad = (n) => String(n).padStart(2, '0');
    el.textContent =
      date.getFullYear() +
      '-' +
      pad(date.getMonth() + 1) +
      '-' +
      pad(date.getDate()) +
      ' ' +
      pad(date.getHours()) +
      ':' +
      pad(date.getMinutes());
    el.title = date.toISOString();
  });

  // 3. Generic confirmation hook for destructive actions
  document.addEventListener('click', (event) => {
    const trigger = event.target.closest('[data-confirm]');
    if (!trigger) return;
    const msg = trigger.getAttribute('data-confirm');
    if (msg && !window.confirm(msg)) {
      event.preventDefault();
    }
  });

  // 4. Copy-to-clipboard buttons
  document.addEventListener('click', async (event) => {
    const button = event.target.closest('[data-copy-target], [data-copy-text]');
    if (!button) return;
    let text = button.getAttribute('data-copy-text') || '';
    const targetId = button.getAttribute('data-copy-target');
    if (targetId) {
      const target = document.getElementById(targetId);
      if (target) text = target.textContent || '';
    }
    if (!text) return;
    const original = button.textContent;
    try {
      await navigator.clipboard.writeText(text);
      button.textContent = '已复制';
      setTimeout(() => {
        button.textContent = original;
      }, 1500);
    } catch (_) {
      button.textContent = '复制失败';
      setTimeout(() => {
        button.textContent = original;
      }, 1500);
    }
  });

  // 5. Segmented tab switcher (e.g. code snippets)
  document.querySelectorAll('[data-tab-group]').forEach((group) => {
    const groupName = group.getAttribute('data-tab-group');
    const buttons = Array.from(group.querySelectorAll('[data-tab]'));
    const panels = Array.from(
      document.querySelectorAll('[data-tab-panel="' + groupName + '"]')
    );
    buttons.forEach((btn) => {
      btn.addEventListener('click', () => {
        const target = btn.getAttribute('data-tab');
        buttons.forEach((b) => {
          const active = b === btn;
          b.classList.toggle('active', active);
          b.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        panels.forEach((p) => {
          p.classList.toggle('hidden', p.getAttribute('data-tab-id') !== target);
        });
      });
    });
  });

  // 6. Bulk select-all & live counter for submissions table
  const selectAll = document.getElementById('select-all-submissions');
  const bulkCount = document.getElementById('bulk-selected-count');
  const bulkSubmit = document.getElementById('bulk-submit');
  if (selectAll) {
    const getBoxes = () => Array.from(document.querySelectorAll('input[name="ids"]'));
    function updateBulkState() {
      const boxes = getBoxes();
      const checked = boxes.filter((cb) => cb.checked).length;
      if (bulkCount) bulkCount.textContent = '已选 ' + checked + ' 项';
      if (bulkSubmit) bulkSubmit.disabled = checked === 0;
      selectAll.checked = boxes.length > 0 && checked === boxes.length;
      selectAll.indeterminate = checked > 0 && checked < boxes.length;
    }
    selectAll.addEventListener('change', () => {
      getBoxes().forEach((cb) => {
        cb.checked = selectAll.checked;
      });
      updateBulkState();
    });
    document.addEventListener('change', (event) => {
      if (event.target && event.target.matches('input[name="ids"]')) {
        updateBulkState();
      }
    });
    updateBulkState();
  }

  // 7. Form editor (fields builder + visual hook builder)
  const form = document.getElementById('form-editor');
  if (!form) return;

  const tbody = document.getElementById('fields-body');
  const template = document.getElementById('field-row-template');
  const countInput = document.getElementById('field_count');
  const slugInput = document.getElementById('slug');
  const initialSlug = slugInput ? slugInput.getAttribute('data-initial-slug') || '' : '';

  function syncRowInputs(row) {
    const typeSelect = row.querySelector('select[data-field="type"]');
    const optionsInput = row.querySelector('input[data-field="options"]');
    const maxLenInput = row.querySelector('input[data-field="max_length"]');
    if (!typeSelect) return;
    const kind = typeSelect.value;
    if (optionsInput) {
      const isSelect = kind === 'select';
      optionsInput.disabled = !isSelect;
      optionsInput.required = isSelect;
    }
    if (maxLenInput) {
      const needsLength = kind !== 'checkbox' && kind !== 'select';
      maxLenInput.disabled = !needsLength;
    }
  }

  function reindexRows() {
    const rows = Array.from(tbody.querySelectorAll('tr'));
    rows.forEach((row, idx) => {
      row.querySelectorAll('[data-field]').forEach((el) => {
        const fieldKey = el.getAttribute('data-field');
        el.name = 'field_' + idx + '_' + fieldKey;
      });
      const upBtn = row.querySelector('[data-move="up"]');
      const downBtn = row.querySelector('[data-move="down"]');
      const removeBtn = row.querySelector('[data-remove]');
      if (upBtn) upBtn.disabled = idx === 0;
      if (downBtn) downBtn.disabled = idx === rows.length - 1;
      if (removeBtn) removeBtn.disabled = rows.length <= 1;
    });
    countInput.value = String(rows.length);
  }

  function bindRow(row) {
    const typeSelect = row.querySelector('select[data-field="type"]');
    if (typeSelect) {
      typeSelect.addEventListener('change', () => syncRowInputs(row));
    }
    const removeBtn = row.querySelector('[data-remove]');
    if (removeBtn) {
      removeBtn.addEventListener('click', () => {
        if (tbody.querySelectorAll('tr').length <= 1) return;
        row.remove();
        reindexRows();
      });
    }
    const upBtn = row.querySelector('[data-move="up"]');
    if (upBtn) {
      upBtn.addEventListener('click', () => {
        const prev = row.previousElementSibling;
        if (prev) {
          tbody.insertBefore(row, prev);
          reindexRows();
        }
      });
    }
    const downBtn = row.querySelector('[data-move="down"]');
    if (downBtn) {
      downBtn.addEventListener('click', () => {
        const next = row.nextElementSibling;
        if (next) {
          tbody.insertBefore(next, row);
          reindexRows();
        }
      });
    }
    syncRowInputs(row);
  }

  tbody.querySelectorAll('tr').forEach(bindRow);
  reindexRows();

  const addButton = document.getElementById('add-field');
  if (addButton) {
    addButton.addEventListener('click', () => {
      const idx = tbody.querySelectorAll('tr').length;
      const html = template.innerHTML.replaceAll('__INDEX__', String(idx));
      tbody.insertAdjacentHTML('beforeend', html);
      bindRow(tbody.lastElementChild);
      reindexRows();
      const firstInput = tbody.lastElementChild.querySelector('input[data-field="name"]');
      if (firstInput) firstInput.focus();
    });
  }

  // 8. Visual Hook Builder (bidirectionally synced with #hooks_json)
  const hooksTextarea = document.getElementById('hooks_json');
  const hookListEl = document.getElementById('hook-list');
  const hookTemplate = document.getElementById('hook-item-template');
  const hookRawDetails = document.getElementById('hook-raw-details');
  const hookParseWarn = document.getElementById('hook-parse-warn');
  const hookChallengeWarn = document.getElementById('hook-challenge-warn');
  const challengeSelect = document.getElementById('challenge_provider');
  const addHookLlm = document.getElementById('add-hook-llm');
  const addHookHttp = document.getElementById('add-hook-http');
  const MAX_HOOKS = 5;

  let visualModeEnabled = true;

  function escapeList(arr) {
    return Array.isArray(arr) ? arr.filter((v) => typeof v === 'string').join(', ') : '';
  }

  function parseList(str) {
    return (str || '')
      .split(',')
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
  }

  function updateHookWarnings() {
    if (!hookListEl) return;
    const items = Array.from(hookListEl.querySelectorAll('.hook-item'));
    const count = items.length;
    if (addHookLlm) addHookLlm.disabled = count >= MAX_HOOKS;
    if (addHookHttp) addHookHttp.disabled = count >= MAX_HOOKS;

    if (hookChallengeWarn && challengeSelect) {
      const hasEnabledLlm = items.some((item) => {
        const type = item.querySelector('[data-hook="type"]').value;
        const enabled = item.querySelector('[data-hook="enabled"]').checked;
        return enabled && type === 'openai_compatible';
      });
      const noChallenge = !challengeSelect.value;
      hookChallengeWarn.classList.toggle('hidden', !(hasEnabledLlm && noChallenge));
    }
  }

  function renderEmptyHookHint() {
    if (!hookListEl) return;
    const hasItems = hookListEl.querySelectorAll('.hook-item').length > 0;
    const existingEmpty = hookListEl.querySelector('.hook-empty');
    if (!hasItems && !existingEmpty) {
      const div = document.createElement('div');
      div.className = 'hook-empty';
      div.textContent = '尚未配置异步 Hook。点击上方按钮添加 LLM 内容审核或 HTTP Webhook。';
      hookListEl.appendChild(div);
    } else if (hasItems && existingEmpty) {
      existingEmpty.remove();
    }
  }

  function serializeHooksToTextarea() {
    if (!hooksTextarea || !hookListEl || !visualModeEnabled) return;
    const items = Array.from(hookListEl.querySelectorAll('.hook-item'));
    const hooks = items.map((item) => {
      const id = item.querySelector('[data-hook="id"]').value.trim();
      const type = item.querySelector('[data-hook="type"]').value;
      const enabled = item.querySelector('[data-hook="enabled"]').checked;
      const timeoutMs = Number(item.querySelector('[data-hook="timeout_ms"]').value) || 5000;
      const maxAttempts = Number(item.querySelector('[data-hook="max_attempts"]').value) || 3;
      const sendFields = parseList(item.querySelector('[data-hook="send_fields"]').value);

      const config = {};
      if (sendFields.length > 0) config.send_fields = sendFields;

      if (type === 'openai_compatible') {
        config.endpoint = item.querySelector('[data-hook="endpoint"]').value.trim();
        config.model = item.querySelector('[data-hook="model"]').value.trim();
        const apiKeyRef = item.querySelector('[data-hook="api_key_ref"]').value.trim();
        if (apiKeyRef) config.api_key_ref = apiKeyRef;
        const maxTokens = Number(item.querySelector('[data-hook="max_tokens"]').value);
        if (maxTokens) config.max_tokens = maxTokens;
        const systemPrompt = item.querySelector('[data-hook="system_prompt"]').value.trim();
        if (systemPrompt) config.system_prompt = systemPrompt;
      } else {
        config.url = item.querySelector('[data-hook="url"]').value.trim();
        const secretRef = item.querySelector('[data-hook="secret_ref"]').value.trim();
        if (secretRef) config.secret_ref = secretRef;
        if (item.querySelector('[data-hook="include_ip"]').checked) {
          config.include_ip = true;
        }
        if (item.querySelector('[data-hook="include_user_agent"]').checked) {
          config.include_user_agent = true;
        }
      }

      return {
        id,
        type,
        enabled,
        timeout_ms: timeoutMs,
        max_attempts: maxAttempts,
        config,
      };
    });

    hooksTextarea.value = JSON.stringify(hooks, null, 2);
    updateHookWarnings();
  }

  function syncHookCardType(card) {
    const type = card.querySelector('[data-hook="type"]').value;
    card.querySelectorAll('[data-hook-section="openai_compatible"]').forEach((el) => {
      el.classList.toggle('hidden', type !== 'openai_compatible');
    });
    card.querySelectorAll('[data-hook-section="http_json"]').forEach((el) => {
      el.classList.toggle('hidden', type !== 'http_json');
    });
    const badge = card.querySelector('[data-hook-type-badge]');
    if (badge) {
      badge.textContent = type === 'openai_compatible' ? 'LLM 审核' : 'HTTP Webhook';
    }
  }

  function createHookCard(data) {
    const fragment = hookTemplate.content.cloneNode(true);
    const card = fragment.querySelector('.hook-item');
    const cfg = data.config && typeof data.config === 'object' ? data.config : {};
    const kind = data.type === 'http_json' ? 'http_json' : 'openai_compatible';

    card.querySelector('[data-hook="id"]').value = data.id || '';
    card.querySelector('[data-hook="type"]').value = kind;
    card.querySelector('[data-hook="enabled"]').checked = data.enabled !== false;
    card.querySelector('[data-hook="timeout_ms"]').value = String(
      data.timeout_ms || (kind === 'openai_compatible' ? 15000 : 5000)
    );
    card.querySelector('[data-hook="max_attempts"]').value = String(data.max_attempts || 3);
    card.querySelector('[data-hook="send_fields"]').value = escapeList(cfg.send_fields);

    card.querySelector('[data-hook="endpoint"]').value = cfg.endpoint || '';
    card.querySelector('[data-hook="model"]').value = cfg.model || '';
    card.querySelector('[data-hook="api_key_ref"]').value = cfg.api_key_ref || '';
    card.querySelector('[data-hook="max_tokens"]').value = String(cfg.max_tokens || 256);
    card.querySelector('[data-hook="system_prompt"]').value = cfg.system_prompt || '';

    card.querySelector('[data-hook="url"]').value = cfg.url || '';
    card.querySelector('[data-hook="secret_ref"]').value = cfg.secret_ref || '';
    card.querySelector('[data-hook="include_ip"]').checked = Boolean(cfg.include_ip);
    card.querySelector('[data-hook="include_user_agent"]').checked = Boolean(
      cfg.include_user_agent
    );

    syncHookCardType(card);

    card.querySelector('[data-hook="type"]').addEventListener('change', () => {
      syncHookCardType(card);
      serializeHooksToTextarea();
    });
    card.querySelectorAll('input, select, textarea').forEach((input) => {
      input.addEventListener('input', serializeHooksToTextarea);
      input.addEventListener('change', serializeHooksToTextarea);
    });
    card.querySelector('[data-hook-remove]').addEventListener('click', () => {
      card.remove();
      renderEmptyHookHint();
      serializeHooksToTextarea();
    });

    return card;
  }

  function hydrateHooksFromTextarea() {
    if (!hooksTextarea || !hookListEl || !hookTemplate) return;
    const raw = hooksTextarea.value.trim() || '[]';
    try {
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed)) throw new Error('must be array');
      visualModeEnabled = true;
      if (hookParseWarn) hookParseWarn.classList.add('hidden');
      hookListEl.innerHTML = '';
      parsed.forEach((entry) => {
        hookListEl.appendChild(createHookCard(entry || {}));
      });
      renderEmptyHookHint();
      updateHookWarnings();
    } catch (_) {
      visualModeEnabled = false;
      if (hookParseWarn) hookParseWarn.classList.remove('hidden');
      if (hookRawDetails) hookRawDetails.open = true;
    }
  }

  if (hooksTextarea && hookListEl && hookTemplate) {
    hydrateHooksFromTextarea();
    hooksTextarea.addEventListener('input', hydrateHooksFromTextarea);
    if (challengeSelect) {
      challengeSelect.addEventListener('change', updateHookWarnings);
    }
    if (addHookLlm) {
      addHookLlm.addEventListener('click', () => {
        if (!visualModeEnabled) return;
        const n = hookListEl.querySelectorAll('.hook-item').length + 1;
        hookListEl.appendChild(
          createHookCard({
            id: n === 1 ? 'llm-review' : 'llm-review-' + n,
            type: 'openai_compatible',
            enabled: true,
            timeout_ms: 15000,
            max_attempts: 3,
            config: {
              endpoint: '',
              model: 'gpt-4o-mini',
              api_key_ref: 'RFORM_HOOK_LLM_API_KEY',
              max_tokens: 256,
              system_prompt: '',
            },
          })
        );
        renderEmptyHookHint();
        serializeHooksToTextarea();
      });
    }
    if (addHookHttp) {
      addHookHttp.addEventListener('click', () => {
        if (!visualModeEnabled) return;
        const n = hookListEl.querySelectorAll('.hook-item').length + 1;
        hookListEl.appendChild(
          createHookCard({
            id: n === 1 ? 'http-review' : 'http-review-' + n,
            type: 'http_json',
            enabled: true,
            timeout_ms: 5000,
            max_attempts: 3,
            config: {
              url: '',
              secret_ref: '',
            },
          })
        );
        renderEmptyHookHint();
        serializeHooksToTextarea();
      });
    }
  }

  form.addEventListener('submit', (event) => {
    if (
      initialSlug &&
      slugInput &&
      slugInput.value.trim() !== initialSlug &&
      !window.confirm(
        '修改 Slug 会导致已部署的前端提交地址失效（旧地址将返回 404）。确认继续保存？'
      )
    ) {
      event.preventDefault();
      return;
    }
    reindexRows();
    if (visualModeEnabled) {
      serializeHooksToTextarea();
    }
  });
})();
