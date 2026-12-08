(function () {
  // Format UTC ISO timestamps into readable local date/time.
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

  // Generic confirmation hook for destructive actions.
  document.addEventListener('click', (event) => {
    const trigger = event.target.closest('[data-confirm]');
    if (!trigger) return;
    const msg = trigger.getAttribute('data-confirm');
    if (msg && !window.confirm(msg)) {
      event.preventDefault();
    }
  });

  // Copy-to-clipboard buttons.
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

  // Bulk select-all checkbox for submissions table.
  const selectAll = document.getElementById('select-all-submissions');
  if (selectAll) {
    const checkboxes = () =>
      Array.from(document.querySelectorAll('input[name="ids"]'));
    selectAll.addEventListener('change', () => {
      checkboxes().forEach((cb) => {
        cb.checked = selectAll.checked;
      });
    });
  }

  // Form schema editor logic.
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
  });
})();
