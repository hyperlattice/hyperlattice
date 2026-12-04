(() => {
  const categories = window.HYPERLATTICE_COMMAND_CATEGORIES || [];
  const commands = window.HYPERLATTICE_COMMANDS || [];
  const reference = document.querySelector('#command-reference');
  const search = document.querySelector('#command-search');
  const clearSearch = document.querySelector('#clear-search');
  const resultCount = document.querySelector('#result-count');
  const noResults = document.querySelector('#no-results');
  const toast = document.querySelector('#toast');
  const aliasTable = document.querySelector('#alias-table');

  const aliases = commands.flatMap((command) =>
    command.aliases.map((alias) => ({ alias, canonical: command.name })),
  );

  document.querySelector('#command-count').textContent = commands.length;
  document.querySelector('#alias-count').textContent = aliases.length;
  document.querySelector('#category-count').textContent = categories.length;
  document.querySelector('#sidebar-count').textContent = `${commands.length} built-ins`;

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function showToast(message) {
    toast.textContent = message;
    toast.classList.add('visible');
    window.clearTimeout(showToast.timeout);
    showToast.timeout = window.setTimeout(() => {
      toast.classList.remove('visible');
    }, 1500);
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const helper = document.createElement('textarea');
      helper.value = text;
      helper.setAttribute('readonly', '');
      helper.style.position = 'fixed';
      helper.style.opacity = '0';
      document.body.appendChild(helper);
      helper.select();
      document.execCommand('copy');
      helper.remove();
    }
    showToast(`Copied ${text}`);
  }

  function commandSearchText(command) {
    return [
      command.name,
      command.syntax,
      command.description,
      command.details,
      command.category,
      ...command.aliases,
    ].join(' ').toLowerCase();
  }

  function renderCommand(command) {
    const article = el('article', 'command-card');
    article.id = `cmd-${command.name}`;
    article.dataset.search = commandSearchText(command);
    article.dataset.name = command.name;

    const top = el('div', 'command-top');
    const headingWrap = el('div');
    const titleRow = el('div', 'command-title-row');
    const title = el('h3', 'command-name', `/${command.name}`);
    title.id = `command-${command.name}`;
    const syntax = el('code', 'command-syntax', command.syntax);
    titleRow.append(title, syntax);
    headingWrap.append(titleRow);

    const actions = el('div', 'command-actions');
    const copy = el('button', 'icon-button', 'Copy');
    copy.type = 'button';
    copy.setAttribute('aria-label', `Copy ${command.syntax}`);
    copy.addEventListener('click', () => copyText(command.syntax));
    const link = el('button', 'icon-button', 'Link');
    link.type = 'button';
    link.setAttribute('aria-label', `Copy link to /${command.name}`);
    link.addEventListener('click', () => {
      const url = new URL(window.location.href);
      url.hash = article.id;
      copyText(url.toString());
    });
    actions.append(copy, link);
    top.append(headingWrap, actions);
    article.append(top);

    article.append(el('p', 'command-description', command.description));
    if (command.details) {
      article.append(el('p', 'command-details', command.details));
    }

    if (command.aliases.length) {
      const meta = el('div', 'command-meta');
      meta.append(el('span', 'pill', command.aliases.length === 1 ? 'Alias' : 'Aliases'));
      for (const alias of command.aliases) {
        const pill = el('span', 'pill');
        const code = document.createElement('code');
        code.textContent = `/${alias}`;
        pill.append(code);
        meta.append(pill);
      }
      article.append(meta);
    }

    if (command.examples.length) {
      const examples = el('div', 'example-list');
      for (const example of command.examples) {
        const code = document.createElement('code');
        code.textContent = example;
        examples.append(code);
      }
      article.append(examples);
    }

    return article;
  }

  function renderReference() {
    for (const category of categories) {
      const section = el('section', 'category-section');
      section.id = `category-${category.id}`;
      section.dataset.category = category.id;

      const header = el('div', 'category-header');
      header.append(el('h3', '', category.title));
      const categoryCommands = commands.filter((command) => command.category === category.id);
      header.append(el('span', '', `${categoryCommands.length} commands`));
      section.append(header);
      section.append(el('p', 'category-description', category.description));

      const list = el('div', 'command-list');
      for (const command of categoryCommands) {
        list.append(renderCommand(command));
      }
      section.append(list);
      reference.append(section);
    }
  }

  function renderAliases() {
    const rows = aliases
      .slice()
      .sort((a, b) => a.alias.localeCompare(b.alias));
    for (const row of rows) {
      const tr = document.createElement('tr');
      const alias = document.createElement('td');
      const canonical = document.createElement('td');
      alias.innerHTML = '';
      canonical.innerHTML = '';
      const aliasCode = document.createElement('code');
      aliasCode.textContent = `/${row.alias}`;
      const canonicalLink = document.createElement('a');
      canonicalLink.href = `#cmd-${row.canonical}`;
      canonicalLink.textContent = `/${row.canonical}`;
      alias.append(aliasCode);
      canonical.append(canonicalLink);
      tr.append(alias, canonical);
      aliasTable.append(tr);
    }
  }

  function applySearch() {
    const query = search.value.trim().toLowerCase();
    let visible = 0;
    const cards = document.querySelectorAll('.command-card');
    cards.forEach((card) => {
      const match = !query || card.dataset.search.includes(query);
      card.hidden = !match;
      if (match) visible += 1;
    });
    document.querySelectorAll('.category-section').forEach((section) => {
      const count = [...section.querySelectorAll('.command-card')].filter((card) => !card.hidden).length;
      section.hidden = count === 0;
      const label = section.querySelector('.category-header span');
      if (label) {
        const total = [...section.querySelectorAll('.command-card')].length;
        label.textContent = query ? `${count} of ${total}` : `${total} commands`;
      }
    });
    resultCount.textContent = query ? `${visible} result${visible === 1 ? '' : 's'}` : '';
    noResults.hidden = visible !== 0;
  }

  function resetSearch() {
    search.value = '';
    applySearch();
    search.focus();
  }

  function observeSections() {
    const navLinks = [...document.querySelectorAll('.nav-link')];
    const byHash = new Map(navLinks.map((link) => [link.getAttribute('href'), link]));
    const sections = [...byHash.keys()]
      .map((hash) => document.querySelector(hash))
      .filter(Boolean);
    const observer = new IntersectionObserver((entries) => {
      const visible = entries
        .filter((entry) => entry.isIntersecting)
        .sort((a, b) => b.intersectionRatio - a.intersectionRatio)[0];
      if (!visible) return;
      navLinks.forEach((link) => link.classList.remove('active'));
      const active = byHash.get(`#${visible.target.id}`);
      if (active) active.classList.add('active');
    }, { rootMargin: '-20% 0px -65% 0px' });
    sections.forEach((section) => observer.observe(section));
  }

  renderReference();
  renderAliases();
  applySearch();
  observeSections();

  search.addEventListener('input', applySearch);
  clearSearch.addEventListener('click', resetSearch);

  document.addEventListener('keydown', (event) => {
    const editing = ['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement?.tagName);
    if ((event.key === '/' && !editing) || ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k')) {
      event.preventDefault();
      search.focus();
      search.select();
    }
    if (event.key === 'Escape' && document.activeElement === search) {
      resetSearch();
    }
  });
})();
