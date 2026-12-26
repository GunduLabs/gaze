// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

import {createHash, randomUUID} from 'node:crypto';
import {mkdir, readFile, readdir, rename, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';

const BACKOFF = [2_000, 5_000, 10_000, 20_000, 40_000];
const BACKOFF_WITH_CACHED_COPY = [2_000, 5_000];
const MAX_RETRY_AFTER = 60_000;

class PermanentError extends Error {}

export class Upstream {
    // These hosts throttle shared CI addresses, so limit concurrent downloads.
    #slots = Array(6).fill(Promise.resolve());
    #nextSlot = 0;
    #used = new Set();
    #cache;

    constructor(name, root = process.env.GAZE_UPSTREAM_CACHE) {
        this.#cache = root ? join(root, name) : null;
    }

    throttled(task) {
        const slot = this.#nextSlot++ % this.#slots.length;
        const result = this.#slots[slot].then(task);
        this.#slots[slot] = result.catch(() => {});
        return result;
    }

    // Pinned sources never change, so a cached copy is used without asking upstream.
    // Anything else is downloaded, and its cached copy only covers for an outage.
    download(url, {mirror, pinned = false, cache = true, key = url, binary = false, retryForbidden = true} = {}) {
        return this.throttled(async () => {
            const cached = cache ? await this.recall(key) : null;
            const decode = body => binary ? body : body.toString('utf8');
            if (pinned && cached) return decode(cached);
            const backoff = cached ? BACKOFF_WITH_CACHED_COPY : BACKOFF;
            const errors = [];
            for (const source of [url, mirror].filter(Boolean)) {
                try {
                    const body = await this.retry(source,
                        () => fetchBody(source, {retryForbidden, rejectHtml: cache && !binary}), backoff);
                    if (cache) await this.remember(key, body);
                    return decode(body);
                } catch (error) {
                    errors.push(error);
                }
            }
            const message = errors.map(error => error.message).join('; ');
            if (!cached) throw new Error(message, {cause: errors[0]});
            warnCached(message);
            return decode(cached);
        });
    }

    async retry(name, task, backoff = BACKOFF) {
        for (let attempt = 0; ; attempt++) {
            try {
                return await task();
            } catch (error) {
                if (error instanceof PermanentError || attempt === backoff.length)
                    throw new Error(`${name}: ${error.message}`, {cause: error});
                await new Promise(resolve => setTimeout(resolve, Math.max(backoff[attempt], error.retryAfter ?? 0)));
            }
        }
    }

    async remember(key, body) {
        if (!this.#cache) return;
        const file = this.#file(key);
        await mkdir(this.#cache, {recursive: true});
        const partial = `${file}.${randomUUID()}.tmp`;
        await writeFile(partial, body);
        await rename(partial, file);
    }

    async recall(key) {
        if (!this.#cache) return null;
        try {
            return await readFile(this.#file(key));
        } catch (error) {
            if (error.code === 'ENOENT') return null;
            throw error;
        }
    }

    async prune() {
        if (!this.#cache) return;
        for (const name of await readdir(this.#cache))
            if (!this.#used.has(name)) await rm(join(this.#cache, name));
    }

    #file(key) {
        const name = createHash('sha256').update(key).digest('hex');
        this.#used.add(name);
        return join(this.#cache, name);
    }
}

export function warnCached(message) {
    const prefix = process.env.GITHUB_ACTIONS ? '::warning::' : 'warning: ';
    console.warn(`${prefix}using the cached copy: ${message.replaceAll('\n', ' ')}`);
}

async function fetchBody(url, {retryForbidden, rejectHtml}) {
    const response = await fetch(url, {signal: AbortSignal.timeout(60_000)});
    if (response.status !== 200) {
        const retryable = response.status >= 500 || response.status === 429
            || (response.status === 403 && retryForbidden);
        const error = new (retryable ? Error : PermanentError)(`HTTP ${response.status}`);
        const seconds = Number(response.headers.get('retry-after'));
        if (seconds > 0) error.retryAfter = Math.min(seconds * 1_000, MAX_RETRY_AFTER);
        throw error;
    }
    const body = Buffer.from(await response.arrayBuffer());
    if (rejectHtml && /^\s*</.test(body.toString('utf8', 0, 256)))
        throw new Error('got an HTML page instead of a source file');
    return body;
}
