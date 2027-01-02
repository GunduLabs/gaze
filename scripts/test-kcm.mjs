// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

// Run with: node scripts/test-kcm.mjs
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {test} from 'node:test';
import vm from 'node:vm';

const source = await readFile(new URL('../integrations/kde/kcm/ui/main.qml', import.meta.url), 'utf8');
const action = source.match(/Kirigami.Action \{([\s\S]*?)\n        \}/)?.[1];
assert.ok(action?.includes('text: i18n("Configure")'), 'find the Configure action');
const handler = action.match(/onTriggered:\s*(\{[\s\S]*\}|[^\n]+)/)?.[1];
assert.ok(handler, 'find the Configure handler');
const enabled = action.match(/^\s*enabled:\s*(.+)$/m)?.[1] ?? 'true';

function module() {
    return {
        depth: 1,
        currentIndex: 0,
        pushed: [],
        push(page) {
            this.pushed.push(page);
            this.depth++;
            this.currentIndex++;
        },
    };
}

function configure(kcm) {
    const context = vm.createContext({kcm});
    assert.equal(vm.runInContext(enabled, context), true, 'Configure must remain enabled');
    vm.runInContext(handler, context);
    assert.equal(kcm.currentIndex, 1, 'Settings must become current');
    assert.equal(kcm.depth, 2, 'only one Settings subpage may exist');
}

test('Configure opens Settings the first time', () => {
    const kcm = module();
    configure(kcm);
    assert.deepEqual(kcm.pushed, ['SettingsPage.qml']);
});

test('Configure reopens a retained Settings page after Back', () => {
    const kcm = module();
    configure(kcm);
    kcm.currentIndex = 0;
    configure(kcm);
    assert.deepEqual(kcm.pushed, ['SettingsPage.qml'], 'reuse the retained page');
});

test('repeated Back/Configure cycles do not accumulate Settings pages', () => {
    const kcm = module();
    for (let i = 0; i < 20; i++) {
        configure(kcm);
        kcm.currentIndex = 0;
    }
    assert.equal(kcm.pushed.length, 1);
});

test('Configure recreates Settings if the host popped the subpage', () => {
    const kcm = module();
    configure(kcm);
    kcm.depth = 1;
    kcm.currentIndex = 0;
    configure(kcm);
    assert.deepEqual(kcm.pushed, ['SettingsPage.qml', 'SettingsPage.qml']);
});

const rename = source.match(/id: renameDialog\n([\s\S]*?)\n    \}/)?.[1];
assert.ok(rename, 'find the rename dialog');
const canRename = rename.match(/readonly property bool canRename: (.+)$/m)?.[1];
assert.ok(canRename, 'find the rename condition');

test('Rename accepts only a new, free, non-empty name', () => {
    const kcm = {hasFace: name => ['default', 'glasses'].includes(name)};
    for (const [newName, expected] of [['', false], ['default', false], ['glasses', false], ['beard', true]]) {
        const context = vm.createContext({kcm, newName, faceName: 'default'});
        assert.equal(vm.runInContext(canRename, context), expected, JSON.stringify(newName));
    }
});

test('every way to confirm a rename respects the condition', () => {
    assert.doesNotMatch(rename, /Kirigami\.Dialog\.Ok/);
    assert.match(rename, /enabled: renameDialog\.canRename/);
    assert.match(rename, /onAccepted: if \(renameDialog\.canRename\) renameDialog\.accept\(\)/);
});

test('the discard prompt closes when enrollment ends behind it', () => {
    assert.match(source, /onEnrollingChanged: if \(!enrolling\) cancelEnrollDialog\.close\(\)/);
});

test('capture does not start when it was cancelled while the claim was pending', async () => {
    const module = await readFile(new URL('../integrations/kde/kcm/gazekcm.cpp', import.meta.url), 'utf8');
    const claimAnd = module.match(/void GazeKcm::claimAnd\(([\s\S]*?)\n\}/)?.[1];
    assert.ok(claimAnd, 'find claimAnd');
    const cancelled = claimAnd.indexOf('if (!active())');
    assert.ok(cancelled > 0, 'the claim reply checks for a cancelled attempt');
    assert.ok(cancelled < claimAnd.indexOf('call(method, args'), 'the check comes before capture starts');
    assert.match(claimAnd.slice(cancelled), /^if \(!active\(\)\) \{\s*if \(!busy\(\)\) \{\s*release\(\);/);
});
