import type { ProposalSignature, ProposalToSign, Signer } from '@openzeppelin/guardian-client';
import type { SignatureScheme } from '../types.js';

export function toGuardianSignature(
  scheme: SignatureScheme,
  signatureHex: string,
  publicKey?: string,
  messageFormat?: 'eip712',
): ProposalSignature {
  if (scheme === 'ecdsa') {
    if (!publicKey) {
      throw new Error('ECDSA signature requires publicKey');
    }
    return {
      scheme: 'ecdsa',
      signature: signatureHex,
      publicKey,
      ...(messageFormat ? { messageFormat } : {}),
    };
  }
  return { scheme: 'falcon', signature: signatureHex };
}

/**
 * The signer's approval of a proposal. A signer that shows the transaction
 * before signing (`signProposal`) is given the summary when the caller has it;
 * every other signer signs the commitment.
 */
export async function buildGuardianSignatureFromSigner(
  signer: Signer,
  commitment: string,
  proposal?: Omit<ProposalToSign, 'commitment'>,
): Promise<ProposalSignature> {
  const signatureHex =
    signer.signProposal && proposal
      ? await signer.signProposal({ commitment, ...proposal })
      : await signer.signCommitment(commitment);
  return toGuardianSignature(signer.scheme, signatureHex, signer.publicKey, signer.proposalMessageFormat);
}
