(function () {
  const form = document.getElementById('form-editor');
  if (!form) return;

  const tbody = document.getElementById('fields-body');
  const template = document.getElementById('field-row-template');
  const countInput = document.getElementById('field_count');
  let nextIndex = Number(countInput.value) || 0;

  function bindRemove(row) {
    const button = row.querySelector('[data-remove]');
    if (button) button.addEventListener('click', () => row.remove());
  }

  tbody.querySelectorAll('tr').forEach(bindRemove);
  document.getElementById('add-field').addEventListener('click', () => {
    const html = template.innerHTML.replaceAll('__INDEX__', String(nextIndex++));
    tbody.insertAdjacentHTML('beforeend', html);
    bindRemove(tbody.lastElementChild);
  });
  form.addEventListener('submit', () => {
    countInput.value = String(nextIndex);
  });
})();
