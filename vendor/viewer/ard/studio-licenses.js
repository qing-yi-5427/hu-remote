import { t } from '../locale/studio.js';

const fields = ['name', 'version', 'license', 'source', 'notice', 'text'];
const normalize = value => value.normalize('NFKC').toLowerCase();

export function licenseOverview(data) {
    const keys = ['name', 'usage', 'license'];
    if (!Array.isArray(data) || !data.length || data.some(entry =>
        !entry || keys.some(key => typeof entry[key] !== 'string' || !entry[key].trim()))) {
        throw new TypeError('Invalid license overview');
    }
    return data;
}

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

function licenseMetadata(entry) {
    return [entry.version && t('版本 {version}', { version: entry.version }), entry.license]
        .filter(Boolean).join(' · ');
}

function overviewRow(entry) {
    const row = element('li');
    const label = element('div', 'deskLicenseOverviewLabel');
    label.append(element('strong', '', entry.name), element('span', '', entry.license));
    row.append(label, element('p', '', t(entry.usage)));
    return row;
}

function licenseText(entry) {
    const body = element('div', 'deskLicenseText');
    const metadata = licenseMetadata(entry);
    if (metadata) body.append(element('p', 'deskLicenseVersion', metadata));
    if (entry.source) {
        const source = element('p');
        source.append(element('strong', '', t('来源')), document.createTextNode(' ' + entry.source));
        body.append(source);
    }
    if (entry.notice) body.append(element('h3', '', t('版权声明')), element('pre', '', entry.notice));
    if (entry.text) body.append(element('h3', '', t('许可证正文')), element('pre', '', entry.text));
    return body;
}

function statusLine() {
    const status = element('p', 'deskLicenseStatus');
    status.setAttribute('role', 'status');
    return status;
}

function localData(filename, status, parse, render) {
    let loaded = false;
    let pending;
    return () => {
        if (loaded || pending) return;
        status.hidden = false;
        status.textContent = t('正在读取许可证…');
        pending = fetch(new URL('../licenses/' + filename, import.meta.url))
            .then(response => {
                if (!response.ok) throw new Error('License data unavailable');
                return response.json();
            })
            .then(parse)
            .then(data => {
                status.hidden = true;
                render(data);
                loaded = true;
            })
            .catch(() => {
                status.hidden = false;
                status.textContent = t('无法读取内置许可证。');
            })
            .finally(() => { pending = null; });
    };
}

function buildPanel() {
    const dialog = element('dialog');
    dialog.id = 'deskLicenses';
    dialog.setAttribute('aria-labelledby', 'deskLicenseHeading');
    const header = element('header');
    const title = element('h2', '', t('开源许可'));
    title.id = 'deskLicenseHeading';
    title.tabIndex = -1;
    const back = element('button', '', t('返回'));
    back.type = 'button';
    header.append(title, back);

    const label = element('label', 'deskLicenseSearch', t('查找组件、版本或许可证'));
    const search = element('input');
    search.type = 'search';
    search.autocomplete = 'off';
    label.append(search);
    const content = element('div', 'deskLicenseContent');
    const overview = element('div');
    const overviewStatus = statusLine();
    const summary = element('ul', 'deskLicenseOverview');
    overview.append(overviewStatus, summary);
    const complete = element('div');
    const status = statusLine();
    const list = element('div');
    complete.append(status, list);
    const detail = element('div');
    content.append(overview, complete, detail);
    const footer = element('footer');
    const full = element('button', '', t('完整许可'));
    full.type = 'button';
    footer.append(full);
    dialog.append(header, label, content, footer);
    document.body.append(dialog);

    let view;
    let returnTo;
    let detailReturn;
    let listScroll;
    let catalog;

    function show(next, heading) {
        view = next;
        title.textContent = heading;
        overview.hidden = footer.hidden = next !== 'overview';
        complete.hidden = label.hidden = next !== 'list';
        detail.hidden = next !== 'detail';
        dialog.classList.toggle('deskLicenseFullView', next !== 'overview');
        content.scrollTop = 0;
    }

    function goBack() {
        if (view === 'detail') {
            show('list', t('完整许可'));
            detail.replaceChildren();
            content.scrollTop = listScroll;
            detailReturn.focus({ preventScroll: true });
        } else if (view === 'list') {
            show('overview', t('开源许可'));
            full.focus({ preventScroll: true });
        } else {
            dialog.close();
            returnTo?.focus({ preventScroll: true });
        }
    }

    function licenseRow(entry) {
        const row = element('button', 'deskLicenseEntry');
        row.type = 'button';
        row.append(element('strong', '', entry.name), element('span', '', licenseMetadata(entry)));
        row.addEventListener('click', () => {
            detailReturn = row;
            listScroll = content.scrollTop;
            detail.replaceChildren(licenseText(entry));
            show('detail', entry.name);
            title.focus({ preventScroll: true });
        });
        return row;
    }

    function render() {
        if (!catalog) return;
        const rows = searchLicenses(catalog, search.value);
        list.replaceChildren(...rows.map(({ entry }) => licenseRow(entry)));
        status.hidden = Boolean(rows.length);
        status.textContent = rows.length ? '' : t('没有匹配的组件。');
        content.scrollTop = 0;
    }

    const loadOverview = localData('overview.json', overviewStatus, licenseOverview,
        data => summary.replaceChildren(...data.map(overviewRow)));
    const loadCatalog = localData('catalog.json', status, licenseIndex, data => {
        catalog = data;
        if (view === 'list') render();
    });

    back.addEventListener('click', goBack);
    full.addEventListener('click', () => {
        show('list', t('完整许可'));
        search.focus();
        if (catalog) render();
        else loadCatalog();
    });
    dialog.addEventListener('cancel', event => {
        event.preventDefault();
        goBack();
    });
    // Keep shortcut keys in this dialog, including when an ARD picker is visible underneath.
    dialog.addEventListener('keydown', event => {
        event.stopPropagation();
        if (event.key !== 'Escape') return;
        event.preventDefault();
        goBack();
    });
    search.addEventListener('input', render);

    return opener => {
        if (dialog.open) return;
        returnTo = opener;
        search.value = '';
        show('overview', t('开源许可'));
        dialog.showModal();
        title.focus({ preventScroll: true });
        loadOverview();
    };
}

let openPanel;
export function openStudioLicenses(opener) {
    openPanel ??= buildPanel();
    openPanel(opener);
}
