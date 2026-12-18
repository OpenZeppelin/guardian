import type { Account } from '@miden-sdk/miden-sdk';
import { AccountInspector, assertCompleteDetectedConfig } from '../inspector.js';
import type { ProcedureName } from '../procedures.js';
import type { ProposalType } from '../types/proposal.js';

interface SerializedApprovalConfig {
  signerCommitments: string[];
  threshold: number;
  procedureThresholds: [ProcedureName, number][];
}

/** The signers and thresholds a proposal is approved under: an account's multisig config. */
export class ApprovalConfig {
  constructor(
    readonly signerCommitments: string[],
    readonly threshold: number,
    readonly procedureThresholds: ReadonlyMap<ProcedureName, number>,
  ) {}

  /** The config `account` stores. Throws on a partial read, which would truncate the signers. */
  static fromAccount(account: Account): ApprovalConfig {
    const detected = AccountInspector.fromAccount(account);
    assertCompleteDetectedConfig(detected);
    return new ApprovalConfig(detected.signerCommitments, detected.threshold, detected.procedureThresholds);
  }

  static fromJson(json: string): ApprovalConfig {
    const parsed = JSON.parse(json) as SerializedApprovalConfig;
    if (
      !Array.isArray(parsed.signerCommitments) ||
      !Number.isInteger(parsed.threshold) ||
      !Array.isArray(parsed.procedureThresholds)
    ) {
      throw new Error('Invalid approval config');
    }
    return new ApprovalConfig(parsed.signerCommitments, parsed.threshold, new Map(parsed.procedureThresholds));
  }

  toJson(): string {
    const serialized: SerializedApprovalConfig = {
      signerCommitments: this.signerCommitments,
      threshold: this.threshold,
      procedureThresholds: [...this.procedureThresholds],
    };
    return JSON.stringify(serialized);
  }

  /**
   * The approvals a proposal of `proposalType` needs: its procedure's threshold if one is set,
   * otherwise the default threshold. A P2ID transfer calls both `send_asset` and `create_note`,
   * and the chain requires the higher of their thresholds.
   */
  effectiveThreshold(proposalType: ProposalType): number {
    if (proposalType === 'p2id') {
      return Math.max(this.procedureThreshold('send_asset'), this.procedureThreshold('create_note'));
    }
    const procedure = procedureOf(proposalType);
    return procedure === null ? this.threshold : this.procedureThreshold(procedure);
  }

  private procedureThreshold(procedure: ProcedureName): number {
    return this.procedureThresholds.get(procedure) ?? this.threshold;
  }
}

/** The procedure whose threshold a proposal type needs, or `null` for the default threshold. */
function procedureOf(proposalType: ProposalType): ProcedureName | null {
  switch (proposalType) {
    case 'p2id':
      return 'send_asset';
    case 'consume_notes':
      return 'receive_asset';
    case 'add_signer':
    case 'remove_signer':
    case 'change_threshold':
      return 'update_signers';
    case 'update_procedure_threshold':
      return 'update_procedure_threshold';
    case 'switch_guardian':
      return 'update_guardian';
    case 'custom':
      return null;
    default: {
      const unreachable: never = proposalType;
      throw new Error(`Unknown proposal type: ${String(unreachable)}`);
    }
  }
}
