/**
 * Fase 1 "store bersama" against the Electron app itself: the app's own store modules
 * (apps/desktop/electron/gateway-connections-store.ts, native-token-store.ts, ui-preferences.ts)
 * on one side, the Rune client's (`hermes_native::store`, through `spikes/gate`'s `f1-store`) on
 * the other, on the same files in a temporary directory.
 *
 * - What the Electron app saved (an imported v2 list with safeStorage envelopes that stay sealed,
 *   a quarantined entry, OAuth sign-ins, a UI preference) appears in the Rune client, each
 *   connection dialable as the app would dial it, and reading changes no byte.
 * - After the Rune client writes (two saves, a sign-in, last-used, a preference), the Electron
 *   app reads everything back, safeStorage entries byte for byte, and writes again on top.
 * - The same for what Settings writes: `f1-store settings` drives the screen's own form model
 *   (rename a sealed entry, a typed token and header, two SSH entries on one host, primary, launch
 *   mode, removal, sign-out), and the Electron app reads the result.
 *
 * Run (Node 26, the desktop app's dependencies installed):
 *   cargo build -p spike-gate --bin f1-store   # in apps/desktop-rune
 *   apps/desktop/node_modules/.bin/vitest run --config apps/desktop-rune/tests-js/vitest.config.mjs
 * `RUNE_STORE_BIN` names another build of f1-store.
 */
import assert from 'node:assert/strict'
import { execFile, execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { promisify } from 'node:util'

import { afterEach, test } from 'vitest'

import {
  createGatewayConnectionsStore,
  GATEWAY_CONNECTION_TOKENS_FILE,
  GATEWAY_CONNECTIONS_FILE,
  readLegacyUserDataRegistry
} from '../../desktop/electron/gateway-connections-store'
import { loadNativeTokenSet } from '../../desktop/electron/native-token-store'
import { readUiPreferences, uiPreferencesPath, writeUiPreferences } from '../../desktop/electron/ui-preferences'

const bin = process.env.RUNE_STORE_BIN || path.resolve(import.meta.dirname, '../target/debug/f1-store')

const dirs: string[] = []

afterEach(() => {
  for (const dir of dirs.splice(0)) {
    fs.rmSync(dir, { force: true, recursive: true })
  }
})

function scratch() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'hermes-rune-store-'))
  dirs.push(dir)
  const root = path.join(dir, 'hermes')
  const userData = path.join(dir, 'userData')
  fs.mkdirSync(root, { recursive: true })
  fs.mkdirSync(userData, { recursive: true })

  return { root, userData }
}

// The Electron test's safeStorage stand-in: "enc:<x>" opens to <x>; "locked:" never opens.
const decrypt = (secret: any) => {
  if (!secret || typeof secret !== 'object') {
    return ''
  }

  if (secret.encoding !== 'safeStorage') {
    return String(secret.value || '')
  }

  const value = Buffer.from(String(secret.value || ''), 'base64').toString('utf8')

  return value.startsWith('enc:') ? value.slice(4) : ''
}

const sealed = (plain: string) => ({ encoding: 'safeStorage', value: Buffer.from(`enc:${plain}`).toString('base64') })
const locked = { encoding: 'safeStorage', value: Buffer.from('locked:x').toString('base64') }
const lockedHeader = { encoding: 'safeStorage', value: Buffer.from('locked:header').toString('base64') }

const storeFor = (root: string, userData: string) =>
  createGatewayConnectionsStore({
    root,
    userData,
    legacyRegistry: () => readLegacyUserDataRegistry(userData, {}),
    decrypt
  })

const readJson = (file: string) => JSON.parse(fs.readFileSync(file, 'utf8'))
const writeJson = (file: string, doc: unknown) => fs.writeFileSync(file, JSON.stringify(doc))

const tokenSet = (access: string) => ({
  accessToken: access,
  refreshToken: `rt-${access}`,
  expiresAt: 99,
  provider: 'p',
  userId: 'u'
})

const rune = (command: 'read' | 'write' | 'settings', root: string) =>
  JSON.parse(execFileSync(bin, [command, root], { encoding: 'utf8', env: { PATH: process.env.PATH } }))

/** A machine the Electron app has used: a v2 list imported from userData, sign-ins, a preference. */
async function electronMachine() {
  const { root, userData } = scratch()
  writeJson(path.join(userData, 'connections.json'), {
    version: 2,
    primary: 'homelab',
    launchMode: 'last-used',
    lastUsed: 'box',
    connections: [
      { id: 'local', kind: 'local', label: 'Studio Mac' },
      {
        id: 'homelab',
        kind: 'remote',
        label: 'Homelab',
        url: 'http://10.0.0.5:9119',
        authMode: 'token',
        token: sealed('tok-1'),
        headers: { 'CF-Access-Client-Id': sealed('cid'), 'CF-Access-Client-Secret': lockedHeader }
      },
      { id: 'gw', kind: 'remote', label: 'OAuth gw', url: 'https://gw.example', authMode: 'oauth' },
      { id: 'stuck', kind: 'remote', label: 'Stuck', url: 'http://stuck:1', authMode: 'token', token: locked },
      {
        id: 'box',
        kind: 'ssh',
        label: 'Box',
        host: 'box.lan',
        user: 'alice',
        port: 2222,
        keyPath: '~/.ssh/id',
        remoteProfile: 'coder'
      }
    ],
    quarantined: [{ reason: 'entry-missing-url', entry: { kind: 'remote', label: 'Broken', token: sealed('q') } }]
  })
  writeJson(path.join(userData, 'native-oauth-tokens.json'), {
    'https://gw.example': sealed(JSON.stringify(tokenSet('gw-at'))),
    'https://pending.example': sealed(JSON.stringify(tokenSet('pending-at'))),
    'https://dead.example': locked
  })
  const store = storeFor(root, userData)
  store.read()
  await writeUiPreferences(uiPreferencesPath(root), { values: { 'hermes.desktop.theme': 'electron-light' } })

  return { root, userData, store }
}

const files = (root: string) =>
  [GATEWAY_CONNECTIONS_FILE, GATEWAY_CONNECTION_TOKENS_FILE, 'ui-preferences.json'].map(name =>
    fs.readFileSync(path.join(root, name), 'utf8')
  )

test('what the Electron app saved appears in the Rune client, sealed entries untouched', async () => {
  const { root, store } = await electronMachine()
  const before = files(root)
  const onDisk = readJson(path.join(root, GATEWAY_CONNECTIONS_FILE))

  const seen = rune('read', root)

  assert.deepEqual(files(root), before, 'reading writes nothing')
  assert.deepEqual(
    seen.registry.connections.map((c: any) => c.id),
    store.read().connections.map(c => c.id)
  )
  // The same normalized list, secrets and envelopes included, as the Electron app wrote it.
  // (`importNotices` is a carried key, outside the normalized list in every implementation; the
  // write test below shows it survives.)
  assert.ok(onDisk.importNotices.length === 2, 'the import named its two sealed secrets')
  for (const key of ['primary', 'launchMode', 'lastUsed', 'connections', 'quarantined']) {
    assert.deepEqual(seen.registry[key], onDisk[key], key)
  }

  const byId = Object.fromEntries(seen.registry.connections.map((c: any) => [c.id, c]))
  assert.deepEqual(byId.stuck.token, locked, 'an undecryptable safeStorage token stays sealed')
  assert.deepEqual(byId.homelab.headers['CF-Access-Client-Secret'], lockedHeader)

  // Each connection dials as the app dials it.
  assert.deepEqual(seen.dials.local, { dials: 'local' })
  assert.deepEqual(seen.dials.box, { dials: 'ssh' })
  assert.deepEqual(seen.dials.homelab, { dials: 'remote', token: true, signedIn: false })
  assert.deepEqual(seen.dials.gw, { dials: 'remote', token: false, signedIn: true }, 'the sign-in Electron imported')
  assert.equal(seen.dials.stuck.token, false, 'a sealed token is not a usable one')
  assert.deepEqual(seen.prefs, { 'hermes.desktop.theme': 'electron-light' })
})

test('the Electron app reads the store after the Rune client writes it, safeStorage included', async () => {
  const { root, userData } = await electronMachine()
  const registryBefore = readJson(path.join(root, GATEWAY_CONNECTIONS_FILE))
  const tokensBefore = readJson(path.join(root, GATEWAY_CONNECTION_TOKENS_FILE))

  const { saved } = rune('write', root)
  const [ssh, remote] = saved

  // The file exactly as the Rune client left it, before any Electron read could repair or
  // re-import anything: every key it had (carried ones like importNotices/importedFrom too).
  const doc = readJson(path.join(root, GATEWAY_CONNECTIONS_FILE))
  for (const key of Object.keys(registryBefore).filter(k => !['revision', 'lastUsed', 'connections'].includes(k))) {
    assert.deepEqual(doc[key], registryBefore[key], `${key} kept by the Rune write`)
  }

  // A fresh Electron process: the list, its sealed entries, every field it had.
  const relaunched = storeFor(root, userData)
  const registry = relaunched.read()
  assert.deepEqual(
    registry.connections.map(c => c.id),
    [...registryBefore.connections.map((c: any) => c.id), ssh, remote]
  )

  for (const before of registryBefore.connections) {
    assert.deepEqual(
      doc.connections.find((c: any) => c.id === before.id),
      before,
      `${before.id} is unchanged`
    )
  }

  assert.deepEqual(doc.quarantined, registryBefore.quarantined)
  assert.deepEqual(doc.importNotices, registryBefore.importNotices)
  assert.equal(doc.lastUsed, ssh)
  assert.ok(doc.revision > registryBefore.revision, 'the revision moved on')
  assert.deepEqual(
    registry.connections.find(c => c.id === ssh),
    { id: ssh, kind: 'ssh', label: 'From Rune', host: 'rune.lan', user: 'bob', port: 2222 }
  )

  // Sign-ins: the Rune client's for gw, everything else as Electron left it.
  const io = relaunched.nativeTokenIo()
  assert.deepEqual(loadNativeTokenSet('https://gw.example', io), {
    accessToken: 'rune-at',
    refreshToken: 'rune-rt',
    expiresAt: 99,
    provider: 'p',
    userId: 'u'
  })
  assert.deepEqual(loadNativeTokenSet('https://pending.example', io), tokenSet('pending-at'))
  const tokens = readJson(path.join(root, GATEWAY_CONNECTION_TOKENS_FILE))
  assert.deepEqual(tokens.undecrypted, tokensBefore.undecrypted, 'a sealed sign-in stays sealed')
  assert.deepEqual(tokens.unbound, tokensBefore.unbound)

  const prefs = readUiPreferences(uiPreferencesPath(root))
  assert.equal(prefs.values['hermes.desktop.theme'], 'rune-dark')

  for (const name of [GATEWAY_CONNECTIONS_FILE, GATEWAY_CONNECTION_TOKENS_FILE, 'ui-preferences.json']) {
    assert.equal(fs.statSync(path.join(root, name)).mode & 0o777, 0o600, name)
  }

  // And on top of the Rune client's write, an Electron write the Rune client reads back.
  relaunched.write({
    ...registry,
    connections: [...registry.connections, { id: 'desk', kind: 'ssh', label: 'Desk', host: 'd' }]
  })
  const again = rune('read', root)
  assert.deepEqual(
    again.registry.connections.map((c: any) => c.id),
    [...registryBefore.connections.map((c: any) => c.id), ssh, remote, 'desk']
  )
  assert.deepEqual(again.dials[remote], { dials: 'remote', token: true, signedIn: false })
})

test('a Rune write waits for a lock another writer holds, and gives up without touching the file', async () => {
  const { root } = await electronMachine()
  const file = path.join(root, GATEWAY_CONNECTIONS_FILE)
  const lockDir = `${file}.lock`
  const before = fs.readFileSync(file, 'utf8')
  const runeAsync = () => promisify(execFile)(bin, ['write', root], { encoding: 'utf8', env: { PATH: process.env.PATH } })

  // Held as Electron holds it (`<store>.lock` + `owner`), released after 600 ms: the write waits.
  fs.mkdirSync(lockDir)
  fs.writeFileSync(path.join(lockDir, 'owner'), 'electron-token')
  const started = Date.now()
  const pending = runeAsync()
  await new Promise(resolve => setTimeout(resolve, 600))
  assert.equal(fs.readFileSync(file, 'utf8'), before, 'nothing written while the lock is held')
  fs.rmSync(lockDir, { recursive: true, force: true })
  await pending
  assert.ok(Date.now() - started >= 600, 'it waited for the release')
  assert.ok(readJson(file).connections.some((c: any) => c.label === 'From Rune'))

  // Held past the 3 s wait (and fresh, so not stale): the write fails and the file is untouched.
  const after = fs.readFileSync(file, 'utf8')
  fs.mkdirSync(lockDir)
  fs.writeFileSync(path.join(lockDir, 'owner'), 'electron-token')
  await assert.rejects(runeAsync())
  assert.equal(fs.readFileSync(file, 'utf8'), after)
  assert.equal(fs.readFileSync(path.join(lockDir, 'owner'), 'utf8'), 'electron-token', 'the holder keeps its lock')
  fs.rmSync(lockDir, { recursive: true, force: true })
})

test('what the Settings screen writes reads back in the Electron app, sealed secrets untouched', async () => {
  const { root, userData } = await electronMachine()
  const before = readJson(path.join(root, GATEWAY_CONNECTIONS_FILE))
  const tokensBefore = readJson(path.join(root, GATEWAY_CONNECTION_TOKENS_FILE))

  const { typedRemote, studio } = rune('settings', root)
  const relaunched = storeFor(root, userData)
  const registry = relaunched.read()
  const byLabel = Object.fromEntries(registry.connections.map((c: any) => [c.label, c])) as Record<string, any>

  // Renaming a sealed entry rewrites no secret: the envelopes are the bytes Electron wrote.
  const homelab = registry.connections.find((c: any) => c.id === 'homelab') as any
  const homelabBefore = before.connections.find((c: any) => c.id === 'homelab')
  assert.equal(homelab.label, 'Homelab renamed')
  assert.deepEqual(homelab.token, homelabBefore.token, 'the sealed token stays sealed, byte for byte')
  assert.deepEqual(homelab.headers, homelabBefore.headers, 'sealed and locked header secrets stay as they were')
  assert.equal(homelab.url, homelabBefore.url)

  // A typed token and header come back as values the Electron app can use.
  const typed = byLabel['Typed remote']
  assert.equal(typed.id, typedRemote)
  assert.equal(typed.url, 'http://typed.lan:9119')
  assert.equal(decrypt(typed.token), 'typed-token')
  assert.equal(decrypt(typed.headers['X-Proxy']), 'typed-header')

  // Two SSH entries for one host stay two entries, told apart by profile.
  const coder = byLabel['Studio coder']
  const plain = byLabel['Studio default']
  assert.ok(coder && plain && coder.id !== plain.id)
  assert.equal(coder.host, 'studio.lan')
  assert.equal(plain.host, 'studio.lan')
  assert.equal(coder.remoteProfile, 'coder')
  assert.equal(plain.remoteProfile, undefined)

  // Primary, launch mode and removal.
  const doc = readJson(path.join(root, GATEWAY_CONNECTIONS_FILE))
  assert.equal(doc.primary, studio)
  assert.equal(doc.launchMode, 'last-used')
  assert.ok(!registry.connections.some((c: any) => c.id === 'stuck'), 'the removed entry is gone')
  assert.deepEqual(doc.quarantined, before.quarantined)
  assert.deepEqual(doc.importNotices, before.importNotices)

  // Everything Settings did not touch is exactly as Electron left it.
  for (const entry of before.connections.filter((c: any) => !['homelab', 'stuck'].includes(c.id))) {
    assert.deepEqual(doc.connections.find((c: any) => c.id === entry.id), entry, `${entry.id} is unchanged`)
  }

  // Signing out removes only that sign-in.
  const io = relaunched.nativeTokenIo()
  assert.equal(loadNativeTokenSet('https://gw.example', io), null, 'signed out')
  assert.deepEqual(loadNativeTokenSet('https://pending.example', io), tokenSet('pending-at'))
  const tokens = readJson(path.join(root, GATEWAY_CONNECTION_TOKENS_FILE))
  assert.deepEqual(tokens.undecrypted, tokensBefore.undecrypted)

  for (const name of [GATEWAY_CONNECTIONS_FILE, GATEWAY_CONNECTION_TOKENS_FILE]) {
    assert.equal(fs.statSync(path.join(root, name)).mode & 0o777, 0o600, name)
  }

  // And an Electron write on top that the Rune client reads back.
  relaunched.write({ ...registry, connections: [...registry.connections, { id: 'desk', kind: 'ssh', label: 'Desk', host: 'd' }] })
  const again = rune('read', root)
  assert.ok(again.registry.connections.some((c: any) => c.id === 'desk'))
  assert.deepEqual(again.dials[typedRemote], { dials: 'remote', token: true, signedIn: false })
})
