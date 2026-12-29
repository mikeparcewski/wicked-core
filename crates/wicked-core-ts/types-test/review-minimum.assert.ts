import type { Core } from '../index'

type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2
  ? true
  : false

export const pauseOnReviewerQuota: Equal<
  Pick<Parameters<Core['launchRun']>[0], 'pauseOnReviewerQuota'>,
  { pauseOnReviewerQuota?: boolean }
> = true

export const reviewRouting: Equal<
  Pick<Parameters<Core['launchRun']>[0], 'reviewRouting'>,
  { reviewRouting?: 'automatic' | 'judge_only' }
> = true
export const supportsRouting: Equal<typeof Core.supportsReviewRouting, () => boolean> = true

const read: Equal<Parameters<Core['reviewMinimum']>, [projectId?: string]> = true
const write: Equal<
  Parameters<Core['setReviewMinimum']>,
  [required: boolean, expectedSequence: number, actorId: string, projectId?: string]
> = true
const readJson: Equal<ReturnType<Core['reviewMinimum']>, Promise<string>> = true
const writeJson: Equal<ReturnType<Core['setReviewMinimum']>, Promise<string>> = true

export const decisionSupported: Equal<typeof Core.supportsJobDecision, () => boolean> = true
export const decisionArgs: Equal<Parameters<Core['jobDecision']>, [runId: string, aboutJson: string]> = true
export const decisionResult: Equal<ReturnType<Core['jobDecision']>, Promise<string>> = true
export const deliveryArgs: Equal<Parameters<Core['deliveryReview']>, [runId: string, tree: string]> = true
export const deliveryJson: Equal<ReturnType<Core['deliveryReview']>, Promise<string>> = true

const approvalRead: Equal<Parameters<Core['deliveryApproval']>, []> = true
const approvalWrite: Equal<
  Parameters<Core['setDeliveryApproval']>,
  [required: boolean, expectedSequence: number, actorId: string]
> = true
const approvalReadJson: Equal<ReturnType<Core['deliveryApproval']>, Promise<string>> = true
const approvalWriteJson: Equal<ReturnType<Core['setDeliveryApproval']>, Promise<string>> = true

export { read, write, readJson, writeJson, approvalRead, approvalWrite, approvalReadJson, approvalWriteJson }
