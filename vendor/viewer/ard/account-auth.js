export const ACCOUNT_FIELDS_ERROR = 'Mac 用户名和密码各需 1 到 63 个 UTF-8 字节，且不能包含空字符。';
export const RSA_RECORD_ERROR = 'Mac 发送的 RSA 登录应答格式无效。';

const FIELD_SIZE = 64;
const MAX_RSA_PAYLOAD = 8192;
const RSA_KEY_HEADER = 6;
const utf8 = new TextEncoder();

export function accountFields({username, password}, output) {
    if ([username, password].some(value => typeof value !== 'string' ||
        value.length === 0 || value.length >= FIELD_SIZE || value.includes('\0') ||
        value.isWellFormed?.() === false)) return false;

    const user = utf8.encode(username);
    const pass = utf8.encode(password);
    const valid = user.length < FIELD_SIZE && pass.length < FIELD_SIZE;
    if (valid && output) {
        output.set(user, 0);
        output[user.length] = 0;
        output.set(pass, FIELD_SIZE);
        output[FIELD_SIZE + pass.length] = 0;
    }
    user.fill(0);
    pass.fill(0);
    return valid;
}

export function rsaPayloadLength(header, keyRecord) {
    const length = new DataView(header.buffer, header.byteOffset, 4).getUint32(0);
    const minimum = keyRecord ? RSA_KEY_HEADER + 1 : 0;
    return length >= minimum && length <= MAX_RSA_PAYLOAD ? length : null;
}

export function rsaKeyLength(header, payloadLength) {
    const size = new DataView(header.buffer, header.byteOffset + 4, RSA_KEY_HEADER).getUint16(4);
    return size > 0 && size <= payloadLength - RSA_KEY_HEADER ? size : null;
}
