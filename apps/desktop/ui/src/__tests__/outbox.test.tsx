import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { Draft, Message, SentMessage } from '../api/types'
import { STORAGE_KEYS } from '../constants/ui'
import { UNDO_SEND_MS, useCompose } from '../hooks/useCompose'
import type { Compose } from '../hooks/useCompose'
import type { Composing } from '../lib/compose'

const send = vi.fn<(draft: Draft) => Promise<SentMessage>>()
const said = vi.fn<(words: { text: string }) => number>()

vi.mock('../api/client', () => ({ sendMessage: (draft: Draft) => send(draft), remindIfNoReply: () => Promise.resolve([]), cancelScheduled: () => Promise.resolve([]), scheduleSend: () => Promise.resolve([]) }))
vi.mock('../lib/writing', () => ({ loadWriting: () => Promise.resolve(), profileOf: () => undefined }))
vi.mock('../lib/feedback', () => ({ toast: (words: { text: string }) => said(words) ?? 0, dismissFeedback: () => undefined }))

const draft: Draft = { from: { name: null, address: 'hello@flung.dev' }, to: [{ name: null, address: 'client@client.example' }], cc: [], bcc: [], subject: 'Quote', text: 'Here', replyToMessage: null, attachments: [] }
const written: Composing = { id: 'draft-1', mode: 'new', draft, updatedAt: '2026-12-01T00:00:00.000Z' }
const copy = { id: 'sent-1' } as Message
const saved = (key: string): Composing[] => JSON.parse(localStorage.getItem(key) ?? '[]') as Composing[]
const outbox = (): Composing[] => saved(STORAGE_KEYS.outbox)
const onSent = vi.fn<(message: Message) => void>()

function open(): { current: Compose } {
  return renderHook(() => useCompose([], [], onSent)).result
}

async function pass(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

/** Resumes the saved draft and presses Send, then waits out the undo window. */
async function sendDraft(): Promise<{ current: Compose }> {
  localStorage.setItem(STORAGE_KEYS.drafts, JSON.stringify([written]))
  const compose = open()
  act(() => compose.current.resume('draft-1'))
  act(() => compose.current.send())
  await pass(UNDO_SEND_MS + 10)
  return compose
}

beforeEach(() => {
  localStorage.clear()
  vi.useFakeTimers()
  send.mockReset()
  said.mockReset()
  onSent.mockReset()
})
afterEach(() => {
  vi.useRealTimers()
})

describe('sending once', () => {
  it('never sends a message again that may have gone, and gives it back saying so', async () => {
    send.mockRejectedValue({ retry: false, unknown: true, message: 'no answer' })
    const compose = await sendDraft()
    expect(outbox()).toEqual([])
    expect(compose.current.open?.unsure).toBe(true)
    expect(compose.current.error).toContain('may have been sent')
    expect(compose.current.drafts.map((item) => item.unsure)).toEqual([true])
    await pass(600_000)
    act(() => void window.dispatchEvent(new Event('online')))
    expect(send).toHaveBeenCalledTimes(1)
  })

  it('treats an error it does not know as one that may have gone', async () => {
    send.mockRejectedValue('the window was closed')
    const compose = await sendDraft()
    await pass(600_000)
    expect(send).toHaveBeenCalledTimes(1)
    expect(compose.current.drafts[0]?.unsure).toBe(true)
  })

  it('counts a message whose copy failed as sent', async () => {
    send.mockResolvedValue({ message: null, copyProblem: 'the disk is full' })
    const compose = await sendDraft()
    await pass(600_000)
    expect(send).toHaveBeenCalledTimes(1)
    expect(said.mock.calls.at(-1)?.[0].text).toBe('Sent, but no copy could be saved')
    expect([outbox(), compose.current.drafts, compose.current.open]).toEqual([[], [], null])
    expect(onSent).not.toHaveBeenCalled()
  })

  it('tries again one that did not go, one try at a time', async () => {
    send.mockRejectedValueOnce({ retry: true, unknown: false, message: 'offline' })
    const compose = await sendDraft()
    expect(compose.current.waiting).toBe(1)
    let arrive: (sent: SentMessage) => void = () => undefined
    send.mockReturnValueOnce(new Promise((resolve) => (arrive = resolve)))
    await pass(60_000)
    expect(send).toHaveBeenCalledTimes(2)
    // A slow try is still going when the timer fires again and the computer comes back online.
    act(() => void window.dispatchEvent(new Event('online')))
    await pass(180_000)
    expect(send).toHaveBeenCalledTimes(2)
    arrive({ message: copy, copyProblem: null })
    await pass(600_000)
    expect(send).toHaveBeenCalledTimes(2)
    expect(onSent).toHaveBeenCalledWith(copy)
    expect(outbox()).toEqual([])
  })

  it('saves that it is sending before it sends, and never resends after a stop in the middle', async () => {
    send.mockImplementation(() => {
      expect(outbox().map((item) => item.sending)).toEqual([true])
      return new Promise(() => undefined)
    })
    await sendDraft()
    expect(send).toHaveBeenCalledTimes(1)

    const next = open()
    await pass(600_000)
    expect(send).toHaveBeenCalledTimes(1)
    expect(next.current.waiting).toBe(0)
    expect(next.current.drafts.map((item) => [item.id, item.unsure])).toEqual([['draft-1', true]])
    act(() => next.current.resume('draft-1'))
    expect(next.current.error).toContain('may have been sent')
  })
})
