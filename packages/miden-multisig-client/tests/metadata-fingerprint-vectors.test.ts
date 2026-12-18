import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import type { ProposalMetadata as GuardianProposalMetadata } from '@openzeppelin/guardian-client';

import { metadataFingerprint } from '../src/multisig/pendingExecution.js';
import { ProposalMetadataCodec } from '../src/proposal/metadata.js';

type WireMetadata = Record<string, unknown>;

interface FingerprintVectors {
  base: WireMetadata;
  cases: { name: string; change: WireMetadata; sameTransaction: boolean }[];
}

function loadVectors(): FingerprintVectors {
  const fixturePath = fileURLToPath(
    new URL('../../../fixtures/miden-multisig-client/metadata-fingerprint-vectors.json', import.meta.url),
  );
  return JSON.parse(readFileSync(fixturePath, 'utf8')) as FingerprintVectors;
}

function fingerprintOf(wire: WireMetadata): string {
  const guardian = Object.fromEntries(
    Object.entries(wire)
      .filter(([, value]) => value !== null)
      .map(([field, value]) => [field.replace(/_([a-z])/g, (_, letter: string) => letter.toUpperCase()), value]),
  ) as GuardianProposalMetadata;
  return metadataFingerprint(ProposalMetadataCodec.fromGuardian(guardian));
}

describe('metadataFingerprint', () => {
  const { base, cases } = loadVectors();
  for (const { name, change, sameTransaction } of cases) {
    it(`matches the shared Rust vector for ${name}`, () => {
      expect(fingerprintOf({ ...base, ...change }) === fingerprintOf(base)).toBe(sameTransaction);
    });
  }
});
