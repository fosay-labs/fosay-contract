// node --test scripts/  (no network: builds ledger entries locally)
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { test } from 'node:test';

import * as S from '@stellar/stellar-sdk';

import {
  DAY_LEDGERS,
  FAIL_BELOW_LEDGERS,
  WARN_BELOW_LEDGERS,
  evaluate,
  fixPlan,
  instanceWasmHash,
  markdown,
  targetsOf,
} from './check-deployment.mjs';

const { xdr, Address } = S;
const record = JSON.parse(fs.readFileSync(new URL('../deployments/testnet.json', import.meta.url), 'utf8'));
const LATEST = 1_000_000;

function instanceData(contractId, wasmHex) {
  return xdr.LedgerEntryData.contractData(
    new xdr.ContractDataEntry({
      ext: new xdr.ExtensionPoint(0),
      contract: new Address(contractId).toScAddress(),
      key: xdr.ScVal.scvLedgerKeyContractInstance(),
      durability: xdr.ContractDataDurability.persistent(),
      val: xdr.ScVal.scvContractInstance(
        new xdr.ScContractInstance({
          executable: xdr.ContractExecutable.contractExecutableWasm(Buffer.from(wasmHex, 'hex')),
          storage: null,
        }),
      ),
    }),
  );
}

/** Every target present, healthy, running the recorded wasm (verifiers run any wasm). */
function healthy(targets, ttl = 60 * DAY_LEDGERS) {
  const found = new Map();
  for (const t of targets) {
    const val = t.kind === 'instance' ? instanceData(t.id, t.expectWasm ?? '11'.repeat(32)) : null;
    found.set(t.key.toXDR('base64'), { val, liveUntilLedgerSeq: LATEST + ttl });
  }
  return found;
}

test('targets cover both FOSAY contracts, their code and the canonical OZ entries', () => {
  const labels = targetsOf(record).map((t) => t.label);
  assert.deepEqual(labels, [
    'fosay-mandate-policy instance',
    'fosay-mandate-policy code',
    'fosay-approvals instance',
    'fosay-approvals code',
    'OZ ed25519 verifier instance',
    'OZ WebAuthn verifier instance',
    'OZ smart account code',
  ]);
});

test('instanceWasmHash reads the executable of a contract instance', () => {
  const { id, wasmHash } = record.contracts.mandatePolicy;
  assert.equal(instanceWasmHash(instanceData(id, wasmHash)), wasmHash);
});

test('all entries present with a long TTL is ok', () => {
  const targets = targetsOf(record);
  const results = evaluate(targets, healthy(targets), LATEST);
  assert.ok(results.every((r) => r.status === 'ok'), JSON.stringify(results));
});

test('a missing (archived) entry fails', () => {
  const targets = targetsOf(record);
  const found = healthy(targets);
  found.delete(targets[3].key.toXDR('base64'));
  const r = evaluate(targets, found, LATEST)[3];
  assert.equal(r.status, 'fail');
  assert.match(r.detail, /not found/);
});

test('an entry returned without a live-until ledger (archived) fails as archived', () => {
  const targets = targetsOf(record);
  const found = healthy(targets);
  const t = targets[1];
  found.set(t.key.toXDR('base64'), { val: null });
  const r = evaluate(targets, found, LATEST)[1];
  assert.equal(r.status, 'fail');
  assert.equal(r.archived, true);
});

test('an instance running other wasm than recorded fails', () => {
  const targets = targetsOf(record);
  const found = healthy(targets);
  const t = targets[0];
  found.set(t.key.toXDR('base64'), { val: instanceData(t.id, 'ab'.repeat(32)), liveUntilLedgerSeq: LATEST + 90 * DAY_LEDGERS });
  const r = evaluate(targets, found, LATEST)[0];
  assert.equal(r.status, 'fail');
  assert.match(r.detail, /record says/);
});

test('TTL thresholds: warn under 30 days, fail under 7', () => {
  const targets = targetsOf(record);
  const warn = evaluate(targets, healthy(targets, WARN_BELOW_LEDGERS - 1), LATEST);
  assert.ok(warn.every((r) => r.status === 'warn'));
  const fail = evaluate(targets, healthy(targets, FAIL_BELOW_LEDGERS - 1), LATEST);
  assert.ok(fail.every((r) => r.status === 'fail'));
});

test('markdown report has one row per entry', () => {
  const targets = targetsOf(record);
  const md = markdown({
    network: 'testnet',
    rpcUrl: 'x',
    latestLedger: LATEST,
    protocolVersion: 30,
    results: evaluate(targets, healthy(targets), LATEST),
  });
  assert.equal(md.split('\n').filter((l) => l.startsWith('| ✅')).length, targets.length);
});

test('fixPlan restores archived entries, then extends them and any short TTL', () => {
  const targets = targetsOf(record);
  const found = healthy(targets);
  found.set(targets[0].key.toXDR('base64'), { val: null }); // archived
  const short = targets[4];
  found.set(short.key.toXDR('base64'), { val: instanceData(short.id, '11'.repeat(32)), liveUntilLedgerSeq: LATEST + DAY_LEDGERS });
  const { restore, extend } = fixPlan(targets, evaluate(targets, found, LATEST));
  assert.deepEqual(restore.map((k) => k.toXDR('base64')), [targets[0].key.toXDR('base64')]);
  assert.deepEqual(extend.map((k) => k.toXDR('base64')), [targets[0], short].map((t) => t.key.toXDR('base64')));
});

test('fixPlan leaves a healthy deployment and a wrong-wasm instance alone', () => {
  const targets = targetsOf(record);
  const found = healthy(targets);
  const t = targets[2];
  found.set(t.key.toXDR('base64'), { val: instanceData(t.id, 'ab'.repeat(32)), liveUntilLedgerSeq: LATEST + 90 * DAY_LEDGERS });
  const { restore, extend } = fixPlan(targets, evaluate(targets, found, LATEST));
  assert.equal(restore.length + extend.length, 0);
});
