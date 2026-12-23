// Checks that the contracts recorded in deployments/<network>.json are still live on chain
// and still run the recorded code. Read-only: it needs no key and submits nothing.
//
//   node check-deployment.mjs                 # deployments/testnet.json
//   node check-deployment.mjs --json          # machine-readable report on stdout
//   STELLAR_RPC_URL=... node check-deployment.mjs
//   node check-deployment.mjs --fix           # testnet only: restore archived entries and
//                                             # extend short TTLs, then check again
//
// For each FOSAY contract it checks that the instance exists, that its executable is the
// recorded wasm hash, and that the instance and its code have enough TTL left. It does
// the same for the canonical OZ verifiers and the OZ account code that FOSAY depends on.
// Exit code: 0 ok (warnings allowed), 1 at least one failure, 2 the check could not run.
//
// --fix submits only RestoreFootprint and ExtendFootprintTTL operations, which anyone may
// send for any entry; they change no contract state. The fee payer is STELLAR_KEEPER_SECRET
// if set, otherwise a throwaway key funded by Friendbot.
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import * as S from '@stellar/stellar-sdk';

const { rpc, xdr, Address, Keypair, Operation, SorobanDataBuilder, TransactionBuilder, BASE_FEE } = S;

export const DAY_LEDGERS = 17_280;
/** Fail below this many ledgers of TTL: an archived entry breaks every agent payment. */
export const FAIL_BELOW_LEDGERS = 7 * DAY_LEDGERS;
/** Warn below this: the app's TTL keeper renews entries it sees under 30 days. */
export const WARN_BELOW_LEDGERS = 30 * DAY_LEDGERS;
/** --fix extends entries to this many ledgers from now. */
export const EXTEND_TO_LEDGERS = 60 * DAY_LEDGERS;

const REPO = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..');

export const instanceKey = (contractId) =>
  xdr.LedgerKey.contractData(
    new xdr.LedgerKeyContractData({
      contract: new Address(contractId).toScAddress(),
      key: xdr.ScVal.scvLedgerKeyContractInstance(),
      durability: xdr.ContractDataDurability.persistent(),
    }),
  );

export const codeKey = (hashHex) =>
  xdr.LedgerKey.contractCode(new xdr.LedgerKeyContractCode({ hash: Buffer.from(hashHex, 'hex') }));

/** Every entry to look up, with what the record says about it. */
export function targetsOf(record) {
  const targets = [];
  for (const [name, c] of Object.entries(record.contracts ?? {})) {
    targets.push({ label: `${c.crate ?? name} instance`, kind: 'instance', id: c.id, expectWasm: c.wasmHash });
    targets.push({ label: `${c.crate ?? name} code`, kind: 'code', hash: c.wasmHash });
  }
  const canon = record.canonical ?? {};
  if (canon.ed25519Verifier)
    targets.push({ label: 'OZ ed25519 verifier instance', kind: 'instance', id: canon.ed25519Verifier });
  if (canon.webauthnVerifier)
    targets.push({ label: 'OZ WebAuthn verifier instance', kind: 'instance', id: canon.webauthnVerifier });
  if (canon.accountWasmHash)
    targets.push({ label: 'OZ smart account code', kind: 'code', hash: canon.accountWasmHash });
  return targets.map((t) => ({ ...t, key: t.kind === 'instance' ? instanceKey(t.id) : codeKey(t.hash) }));
}

/** The wasm hash (hex) an instance entry runs, or null if it isn't a wasm instance. */
export function instanceWasmHash(entryData) {
  if (entryData.switch().name !== 'contractData') return null;
  const val = entryData.contractData().val();
  if (val.switch().name !== 'scvContractInstance') return null;
  const exec = val.instance().executable();
  return exec.switch().name === 'contractExecutableWasm' ? exec.wasmHash().toString('hex') : null;
}

/**
 * Pure verdict for each target. `found` maps a ledger key (base64 XDR) to
 * `{ val, liveUntilLedgerSeq }` as returned by RPC getLedgerEntries.
 */
export function evaluate(targets, found, latestLedger) {
  return targets.map((t) => {
    const hit = found.get(t.key.toXDR('base64'));
    const base = { label: t.label, ref: t.id ?? t.hash };
    if (!hit) return { ...base, status: 'fail', detail: 'not found (missing or archived)' };
    // RPC returns archived (evicted) persistent entries without liveUntilLedgerSeq.
    if (hit.liveUntilLedgerSeq === undefined || hit.liveUntilLedgerSeq < latestLedger)
      return { ...base, status: 'fail', archived: true, detail: 'archived: TTL ran out, needs RestoreFootprint' };
    const ttl = hit.liveUntilLedgerSeq - latestLedger;
    const days = (ttl / DAY_LEDGERS).toFixed(1);
    if (t.kind === 'instance' && t.expectWasm) {
      const running = instanceWasmHash(hit.val);
      if (running !== t.expectWasm)
        return { ...base, ttl, status: 'fail', detail: `runs wasm ${running ?? 'none'}, record says ${t.expectWasm}` };
    }
    if (ttl < FAIL_BELOW_LEDGERS) return { ...base, ttl, status: 'fail', detail: `TTL ${days} days left` };
    if (ttl < WARN_BELOW_LEDGERS) return { ...base, ttl, status: 'warn', detail: `TTL ${days} days left` };
    return { ...base, ttl, status: 'ok', detail: `TTL ${days} days left` };
  });
}

export function markdown(report) {
  const icon = { ok: '✅', warn: '⚠️', fail: '❌' };
  const lines = [
    `### FOSAY deployment check: ${report.network}`,
    '',
    `Ledger ${report.latestLedger}, protocol ${report.protocolVersion}, RPC ${report.rpcUrl}`,
    '',
    '| | Entry | ID / hash | Result |',
    '|---|---|---|---|',
    ...report.results.map((r) => `| ${icon[r.status]} | ${r.label} | \`${r.ref}\` | ${r.detail} |`),
  ];
  return lines.join('\n');
}

/** Keys --fix acts on: archived entries to restore, and live ones under the warn line to extend. */
export function fixPlan(targets, results) {
  const restore = [];
  const extend = [];
  results.forEach((r, i) => {
    if (r.archived) restore.push(targets[i].key);
    if (r.archived || r.status === 'warn' || (r.status === 'fail' && r.ttl !== undefined && r.ttl < FAIL_BELOW_LEDGERS))
      extend.push(targets[i].key);
  });
  return { restore, extend };
}

async function submit(server, passphrase, source, op, sorobanData) {
  const account = await server.getAccount(source.publicKey());
  const tx = new TransactionBuilder(account, { fee: BASE_FEE, networkPassphrase: passphrase })
    .addOperation(op)
    .setSorobanData(sorobanData)
    .setTimeout(120)
    .build();
  const prepared = await server.prepareTransaction(tx);
  prepared.sign(source);
  const sent = await server.sendTransaction(prepared);
  if (sent.status === 'ERROR') throw new Error(`send failed: ${JSON.stringify(sent.errorResult ?? sent.status)}`);
  const res = await server.pollTransaction(sent.hash, { attempts: 30 });
  if (res.status !== 'SUCCESS') throw new Error(`tx ${sent.hash} ${res.status}`);
  return sent.hash;
}

async function feePayer(server, net) {
  if (process.env.STELLAR_KEEPER_SECRET) return Keypair.fromSecret(process.env.STELLAR_KEEPER_SECRET);
  if (!net.friendbotUrl) throw new Error('no STELLAR_KEEPER_SECRET and this network has no Friendbot');
  const kp = Keypair.random();
  const r = await fetch(`${net.friendbotUrl}?addr=${kp.publicKey()}`);
  if (!r.ok) throw new Error(`friendbot ${r.status}`);
  return kp;
}

/** Restores archived entries and extends short TTLs. Testnet only. Returns tx hashes. */
export async function fix({ network = 'testnet', rpcUrl } = {}) {
  if (network !== 'testnet') throw new Error('--fix only runs on testnet');
  const { server, net, targets, report } = await inspect({ network, rpcUrl });
  const { restore, extend } = fixPlan(targets, report.results);
  const txs = [];
  if (restore.length === 0 && extend.length === 0) return txs;
  const source = await feePayer(server, net);
  if (restore.length > 0) {
    const data = new SorobanDataBuilder().setReadWrite(restore).build();
    txs.push({ op: 'restore', entries: restore.length, hash: await submit(server, net.passphrase, source, Operation.restoreFootprint({}), data) });
  }
  if (extend.length > 0) {
    const data = new SorobanDataBuilder().setReadOnly(extend).build();
    const op = Operation.extendFootprintTtl({ extendTo: EXTEND_TO_LEDGERS });
    txs.push({ op: 'extend', entries: extend.length, hash: await submit(server, net.passphrase, source, op, data) });
  }
  return txs;
}

async function inspect({ network, rpcUrl }) {
  const file = path.join(REPO, 'deployments', `${network}.json`);
  const record = JSON.parse(fs.readFileSync(file, 'utf8'));
  const url = rpcUrl ?? process.env.STELLAR_RPC_URL ?? record.rpcUrl;
  const server = new rpc.Server(url);
  const net = await server.getNetwork();
  if (record.networkPassphrase && net.passphrase !== record.networkPassphrase)
    throw new Error(`RPC ${url} serves "${net.passphrase}", record is for "${record.networkPassphrase}"`);
  const targets = targetsOf(record);
  const res = await server.getLedgerEntries(...targets.map((t) => t.key));
  const found = new Map(res.entries.map((e) => [e.key.toXDR('base64'), e]));
  const report = {
    network,
    rpcUrl: url,
    latestLedger: res.latestLedger,
    protocolVersion: net.protocolVersion,
    results: evaluate(targets, found, res.latestLedger),
  };
  return { server, net, targets, report };
}

export async function check({ network = 'testnet', rpcUrl } = {}) {
  return (await inspect({ network, rpcUrl })).report;
}

async function main() {
  const asJson = process.argv.includes('--json');
  const network = process.env.STELLAR_NETWORK ?? 'testnet';
  let report;
  try {
    if (process.argv.includes('--fix')) {
      for (const t of await fix({ network })) console.error(`${t.op}: ${t.entries} entries, tx ${t.hash}`);
    }
    report = await check({ network });
  } catch (e) {
    console.error(`deployment check could not run: ${e instanceof Error ? e.message : String(e)}`);
    process.exit(2);
  }
  const md = markdown(report);
  console.log(asJson ? JSON.stringify(report, null, 2) : md);
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${md}\n`);
  process.exit(report.results.some((r) => r.status === 'fail') ? 1 : 0);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
