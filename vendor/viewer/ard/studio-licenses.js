import { t } from '../locale/studio.js';

const fields = ['name', 'version', 'license', 'source', 'notice', 'text'];
const normalize = value => value.normalize('NFKC').toLowerCase();

export function licenseIndex(catalog) {
    if (!Array.isArray(catalog) || !catalog.length || catalog.some(entry =>
        !entry || fields.some(key => typeof entry[key] !== 'string'))) {
        throw new TypeError('Invalid license catalog');
    }
    return catalog.map(entry => ({
        entry,
        search: normalize([entry.name, entry.version, entry.license, entry.source].join(' ')),
    }));
}

export function searchLicenses(index, query) {
    const words = normalize(query).trim().split(/\s+/).filter(Boolean);
    return index.filter(({ search }) => words.every(word => search.includes(word)));
}

function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function licenseRow(entry) {
    const row = element('details', 'deskLicenseEntry');
    const label = element('summary');
    const metadata = [entry.version && t('版本 {version}', { version: entry.version }), entry.license]
        .filter(Boolean).join(' · ');
    label.append(element('strong', '', entry.name), element('span', '', metadata));
    row.append(label);
    row.addEventListener('toggle', () => {
        if (!row.open || row.childElementCount > 1) return;
        const body = element('div', 'deskLicenseText');
        if (entry.source) {
            const source = element('p');
            source.append(element('strong', '', t('来源')), document.createTextNode(' ' + entry.source));
            body.append(source);
        }
        if (entry.notice) body.append(element('h3', '', t('版权声明')), element('pre', '', entry.notice));
        if (entry.text) body.append(element('h3', '', t('许可证正文')), element('pre', '', entry.text));
        row.append(body);
    });
    return row;
}

function buildPanel() {
    const dialog = element('dialog');
    dialog.id = 'deskLicenses';
    dialog.setAttribute('aria-labelledby', 'deskLicenseHeading');
    const header = element('header');
    const title = element('h2', '', t('开源许可'));
    title.id = 'deskLicenseHeading';
    const back = element('button', '', t('返回'));
    back.type = 'button';
    header.append(title, back);

    const label = element('label', 'deskLicenseSearch', t('查找组件、版本或许可证'));
    const search = element('input');
    search.type = 'search';
    search.autocomplete = 'off';
    label.append(search);
    const content = element('div', 'deskLicenseContent');
    const status = element('p', 'deskLicenseStatus');
    status.setAttribute('role', 'status');
    const list = element('div');
    content.append(status, list);
    dialog.append(header, label, content);
    document.body.append(dialog);

    let returnTo;
    let catalog;
    let pending;

    function dismiss() {
        dialog.close();
        returnTo?.focus({ preventScroll: true });
    }

    function render() {
        if (!catalog) return;
        const rows = searchLicenses(catalog, search.value);
        list.replaceChildren(...rows.map(({ entry }) => licenseRow(entry)));
        status.hidden = Boolean(rows.length);
        status.textContent = rows.length ? '' : t('没有匹配的组件。');
        content.scrollTop = 0;
    }

    back.addEventListener('click', dismiss);
    dialog.addEventListener('cancel', event => {
        event.preventDefault();
        dismiss();
    });
    // Keep shortcut keys in this dialog, including when an ARD picker is visible underneath.
    dialog.addEventListener('keydown', event => {
        event.stopPropagation();
        if (event.key !== 'Escape') return;
        event.preventDefault();
        dismiss();
    });
    search.addEventListener('input', render);

    return opener => {
        if (dialog.open) return;
        returnTo = opener;
        search.value = '';
        dialog.showModal();
        search.focus();
        if (catalog) {
            render();
        } else if (!pending) {
            status.hidden = false;
            status.textContent = t('正在读取许可证…');
            pending = fetch(new URL('../licenses/catalog.json', import.meta.url))
                .then(response => {
                    if (!response.ok) throw new Error('License catalog unavailable');
                    return response.json();
                })
                .then(data => { catalog = licenseIndex(data); render(); })
                .catch(() => { status.textContent = t('无法读取内置许可证。'); })
                .finally(() => { pending = null; });
        }
    };
}

let openPanel;
export function openStudioLicenses(opener) {
    openPanel ??= buildPanel();
    openPanel(opener);
}
