const languages = ['zh-CN', 'zh-TW', 'en', 'de', 'fr', 'es', 'ja', 'ko'];
const upstreamMessages = new Map([
    ['Are you sure you want to disconnect the session?', '确定要断开此会话吗？'],
    ['Credentials are required', '需要输入登录凭据'],
    ['Failed to connect to server', '无法连接到服务器'],
    ['Failed to connect to server: ', '无法连接到服务器：'],
    ['Internal error', '内部错误'],
    ['New connection has been rejected', '新的连接请求已被拒绝'],
    ['New connection has been rejected with reason: ', '新的连接请求已被拒绝，原因：'],
    ['Running without HTTPS is not recommended, crashes or other issues are likely.',
        '不建议在没有 HTTPS 的情况下运行，可能会出现崩溃或其他问题。'],
    ['Something went wrong, connection is closed', '连接出现问题，已关闭'],
]);
const settings = globalThis.window?.perchDeskLocale;

export const language = languages.includes(settings?.language) ? settings.language : 'zh-CN';
export const upstreamLanguage = language.replace('-', '_');

export function t(key, variables = {}) {
    const own = (dict) => dict && Object.hasOwn(dict, key) && dict[key];
    const phrase = language === 'zh-CN' ? key :
        own(settings?.phrases) || own(settings?.english) || key;
    return phrase.replace(/\{([A-Za-z][A-Za-z0-9]*)\}/g,
        (token, name) => Object.hasOwn(variables, name) ? String(variables[name]) : token);
}

export function upstreamFallback(english) {
    const key = upstreamMessages.get(english);
    if (!key) return english;
    return t(key) + (english.endsWith(' ') ? ' ' : '');
}

// These keys come from the bundled markup. Runtime text such as usernames,
// clipboard contents and paths is never passed through the message catalog.
export function applyStaticTranslations(root = document) {
    for (const element of root.querySelectorAll('[data-studio-text]')) {
        const source = [...element.childNodes].find(node =>
            node.nodeType === Node.TEXT_NODE && node.data.trim());
        const translation = t(element.dataset.studioText);
        if (source) source.data = translation;
        else element.prepend(translation);
    }
    for (const [marker, attribute] of [
        ['title', 'title'], ['alt', 'alt'], ['value', 'value'],
        ['placeholder', 'placeholder'], ['hint', 'data-hint'],
    ]) {
        const source = 'data-studio-' + marker;
        for (const element of root.querySelectorAll('[' + source + ']')) {
            if (attribute === 'value' && !['button', 'submit', 'reset'].includes(element.type)) continue;
            element.setAttribute(attribute, t(element.getAttribute(source)));
        }
    }
}
