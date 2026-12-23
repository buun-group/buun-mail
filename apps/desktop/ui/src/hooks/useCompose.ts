import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { cancelScheduled, remindIfNoReply, scheduleSend, sendMessage } from '../api/client'
import type { Contact, Draft, Message, SendFailure, Sendable, Workspace } from '../api/types'
import { STORAGE_KEYS } from '../constants/ui'
import { IconSend } from '../icons'
import type { ComposeMode, Composing, Original } from '../lib/compose'
import { forwardBlock, forwardSubject, fromChoices, quote, replyAllCc, replySubject, replyTarget, signatureFor, startingText } from '../lib/compose'
import { dismissFeedback, toast } from '../lib/feedback'
import { formatListed } from '../lib/time'
import { loadWriting, profileOf } from '../lib/writing'

/** How long Undo stays possible after Send, before the message really goes. */
export const UNDO_SEND_MS = 5_000

/** How often the outbox tries again while something waits in it. */
const RETRY_MS = 60_000

export interface Compose {
  /** The message being written, or null when no compose window is open. */
  open: Composing | null
  /** Why the last send was refused, shown in the compose window until it changes. */
  error: string | null
  minimized: boolean
  setMinimized: (minimized: boolean) => void
  /** Starts a new message, or a reply, reply all or forward of `original`. */
  start: (mode: ComposeMode, original: Original | null, to?: Contact[]) => void
  /** Opens a saved draft. */
  resume: (id: string) => void
  /** Saves a change to the open message as a draft. */
  change: (draft: Draft) => void
  /** Closes and forgets the open message, with Undo. */
  discard: () => void
  /** Sends the open message after a short Undo window. */
  send: () => void
  /** Schedules the open message to go at `at`, with Undo. */
  sendLater: (at: Date) => void
  /** Asks to be reminded if nobody answers the open message within `days` days, or not (null). */
  setRemind: (days: number | null) => void
  /** Every saved draft, newest first. */
  drafts: Composing[]
  /** Forgets one saved draft. */
  deleteDraft: (id: string) => void
  /** How many messages wait to be sent again. */
  waiting: number
}

function load<T>(key: string): T[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(key) ?? '[]')
    return Array.isArray(parsed) ? (parsed as T[]) : []
  } catch {
    return []
  }
}

function store(key: string, list: unknown[]): void {
  try {
    localStorage.setItem(key, JSON.stringify(list))
  } catch {
    // Storage can be off; drafts then last only while the app is open.
  }
}

const newId = (): string => `draft-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
/** An answer that does not say it is safe to try again is treated as a message that may have gone. */
const failureOf = (error: unknown): SendFailure => {
  if (typeof error === 'object' && error !== null && 'message' in error && 'retry' in error) {
    const { retry, unknown, message } = error as SendFailure
    return { retry: retry && !unknown, unknown, message }
  }
  return { retry: false, unknown: true, message: error instanceof Error ? error.message : String(error) }
}

/** The message as written, without what the outbox or the drafts noted on it. */
const plain = ({ sending: _sending, unsure: _unsure, ...written }: Composing): Composing => written

/** What was saved, once. A message the app was sending when it stopped may have gone, so it comes back as a draft that says so. */
function restore(): { drafts: Composing[]; outbox: Composing[] } {
  const saved = load<Composing>(STORAGE_KEYS.outbox)
  const drafts = load<Composing>(STORAGE_KEYS.drafts)
  const stopped = saved.filter((item) => item.sending === true)
  if (stopped.length === 0) return { drafts, outbox: saved }
  const all = [...stopped.map((item): Composing => ({ ...plain(item), unsure: true })), ...drafts.filter((item) => !stopped.some((known) => known.id === item.id))]
  const outbox = saved.filter((item) => item.sending !== true)
  store(STORAGE_KEYS.drafts, all)
  store(STORAGE_KEYS.outbox, outbox)
  return { drafts: all, outbox }
}

/**
 * Writing mail: one compose window at a time, saved as a draft as it changes; Send with a few seconds to Undo; and an
 * outbox that keeps a message that certainly did not go (offline, the service busy) and tries again every minute and
 * when the computer comes back online. A refused message reopens with the reason, and so does one that may have gone:
 * that one is never tried again by itself.
 */
export function useCompose(workspaces: readonly Workspace[], sendable: readonly Sendable[], onSent: (message: Message) => void, currentWorkspace: string | null = null): Compose {
  const { t } = useTranslation('compose')
  const [open, setOpen] = useState<Composing | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [minimized, setMinimized] = useState(false)
  const [restored] = useState(restore)
  const [drafts, setDrafts] = useState<Composing[]>(restored.drafts)
  const [outbox, setOutbox] = useState<Composing[]>(restored.outbox)
  // The outbox as it is this moment, saved before a message is handed over and not at the next render.
  const queue = useRef(restored.outbox)
  // The messages being sent now, so the timer, the online listener and Send never send one twice.
  const inFlight = useRef(new Set<string>())

  const saveDrafts = useCallback((next: (current: Composing[]) => Composing[]) => {
    setDrafts((current) => {
      const list = next(current)
      store(STORAGE_KEYS.drafts, list)
      return list
    })
  }, [])

  const saveOutbox = useCallback((next: (current: Composing[]) => Composing[]) => {
    queue.current = next(queue.current)
    store(STORAGE_KEYS.outbox, queue.current)
    setOutbox(queue.current)
  }, [])

  const show = (composing: Composing): void => {
    setOpen(composing)
    setError(composing.unsure === true ? t('unsure') : null)
    setMinimized(false)
  }

  const start = (mode: ComposeMode, original: Original | null, to: Contact[] = []): void => {
    const choices = fromChoices(workspaces, sendable, original)
    // The workspace's own profile: its address for new mail, and its signature in place of the sender's.
    const profile = profileOf(original?.message.workspace ?? currentWorkspace)
    const preferred = original === null && profile !== undefined && profile.from !== '' ? choices.find((choice) => choice.address === profile.from) : undefined
    const from = preferred ?? choices[0] ?? { name: null, address: sendable[0] === undefined ? '' : `@${sendable[0].domain}` }
    const signature = profile !== undefined && profile.signature.trim() !== '' ? profile.signature : signatureFor(from.address, sendable)
    const carried =
      original === null ? '' : mode === 'forward' ? forwardBlock(original, { title: t('forward.title'), from: t('fields.from'), date: t('forward.date'), subject: t('fields.subject'), to: t('fields.to') }) : quote(original, (when, who) => t('quoteLine', { when, who }))
    const draft: Draft = {
      from,
      to: original === null || mode === 'forward' ? to : replyTarget(original),
      cc: original !== null && mode === 'replyAll' ? replyAllCc(original, from.address) : [],
      bcc: [],
      subject: original === null ? '' : mode === 'forward' ? forwardSubject(original.message.subject) : replySubject(original.message.subject),
      text: startingText(signature, carried),
      replyToMessage: original !== null && mode !== 'forward' ? original.message.id : null,
      attachments: original !== null && mode === 'forward' ? (original.attachments ?? []).filter((file) => !file.inline).map((file) => ({ name: file.name, size: file.size, fromMessage: [original.message.id, file.index] as [string, number] })) : [],
    }
    show({ id: newId(), mode, draft, updatedAt: new Date().toISOString() })
  }

  const change = (draft: Draft): void => {
    if (open === null) return
    const next = { ...open, draft, updatedAt: new Date().toISOString() }
    setOpen(next)
    setError(null)
    saveDrafts((current) => [next, ...current.filter((item) => item.id !== next.id)])
  }

  const deleteDraft = useCallback((id: string) => saveDrafts((current) => current.filter((item) => item.id !== id)), [saveDrafts])

  const discard = (): void => {
    if (open === null) return
    const gone = open
    setOpen(null)
    deleteDraft(gone.id)
    toast({
      text: t('discarded'),
      tone: 'done',
      undo: () => {
        show(gone)
        saveDrafts((current) => [gone, ...current])
      },
    })
  }

  // The latest callback, for a send that ends after a render.
  const latest = useRef({ onSent })
  useEffect(() => {
    latest.current = { onSent }
  })

  /** Hands one message over now: Sent on success, the outbox when it certainly did not go, back to the person on a refusal or when it may have gone. */
  const deliver = useCallback(
    (item: Composing, fromOutbox: boolean) => {
      const composing = plain(item)
      if (inFlight.current.has(composing.id)) return
      inFlight.current.add(composing.id)
      const others = (current: Composing[]): Composing[] => current.filter((known) => known.id !== composing.id)
      saveOutbox((current) => [{ ...composing, sending: true }, ...others(current)])
      sendMessage(composing.draft)
        .then(({ message, copyProblem }) => {
          saveOutbox(others)
          if (message === null) {
            toast({ text: t('sentNoCopy'), detail: copyProblem ?? '', tone: 'problem' })
            return
          }
          toast({ text: t('sent'), detail: composing.draft.to.map((person) => person.address).join(', '), tone: 'done', glyph: IconSend })
          latest.current.onSent(message)
          if (composing.remindDays !== undefined) void remindIfNoReply(message.id, composing.remindDays).catch(() => undefined)
        })
        .catch((cause: unknown) => {
          const failure = failureOf(cause)
          if (failure.retry) {
            saveOutbox((current) => [composing, ...others(current)])
            if (!fromOutbox) toast({ text: t('queued'), detail: failure.message, tone: 'info' })
            return
          }
          saveOutbox(others)
          const back: Composing = failure.unknown ? { ...composing, unsure: true } : composing
          saveDrafts((current) => [back, ...others(current)])
          setOpen(back)
          setMinimized(false)
          setError(failure.unknown ? t('unsure') : failure.message)
          toast({ text: t(failure.unknown ? 'maybeSent' : 'refused'), detail: failure.message, tone: 'problem' })
        })
        .finally(() => inFlight.current.delete(composing.id))
    },
    [saveDrafts, saveOutbox, t],
  )

  const send = (): void => {
    if (open === null) return
    const outgoing = open
    setOpen(null)
    deleteDraft(outgoing.id)
    let cancelled = false
    const timer = window.setTimeout(() => {
      dismissFeedback(sending)
      if (!cancelled) deliver(outgoing, false)
    }, UNDO_SEND_MS)
    const sending = toast({
      text: t('sending'),
      detail: outgoing.draft.subject || t('noSubject'),
      tone: 'info',
      glyph: IconSend,
      undo: () => {
        cancelled = true
        window.clearTimeout(timer)
        show(outgoing)
        saveDrafts((current) => [outgoing, ...current])
      },
    })
  }

  const sendLater = (at: Date): void => {
    if (open === null) return
    const outgoing = open
    scheduleSend(outgoing.draft, at, outgoing.remindDays ?? null)
      .then((list) => {
        setOpen(null)
        deleteDraft(outgoing.id)
        const scheduled = list.find((item) => item.subject === outgoing.draft.subject && Date.parse(item.sendAt) === Math.floor(at.getTime() / 1000) * 1000)
        toast({
          text: t('scheduled', { when: formatListed(at.toISOString()) }),
          detail: outgoing.draft.subject || t('noSubject'),
          tone: 'done',
          glyph: IconSend,
          ...(scheduled === undefined
            ? {}
            : {
                undo: () => {
                  void cancelScheduled(scheduled.id)
                  show(outgoing)
                  saveDrafts((current) => [outgoing, ...current])
                },
              }),
        })
      })
      .catch((cause: unknown) => setError(cause instanceof Error ? cause.message : String(cause)))
  }

  const setRemind = (days: number | null): void => {
    setOpen((current) => {
      if (current === null) return current
      const { remindDays: _was, ...rest } = current
      return days === null ? rest : { ...rest, remindDays: days }
    })
  }

  // The templates and workspace profiles, read once so a new message can start from them at once.
  useEffect(() => {
    void loadWriting().catch(() => undefined)
  }, [])

  // Tries the outbox again every minute while it holds something, and the moment the computer is back online.
  const waiting = outbox.filter((item) => item.sending !== true).length
  useEffect(() => {
    if (waiting === 0) return
    const retry = (): void => queue.current.forEach((item) => deliver(item, true))
    const timer = window.setInterval(retry, RETRY_MS)
    window.addEventListener('online', retry)
    return () => {
      window.clearInterval(timer)
      window.removeEventListener('online', retry)
    }
  }, [waiting, deliver])

  return {
    open,
    error,
    minimized,
    setMinimized,
    start,
    resume: (id) => {
      const found = drafts.find((item) => item.id === id)
      if (found !== undefined) show(found)
    },
    change,
    discard,
    send,
    sendLater,
    setRemind,
    drafts,
    deleteDraft,
    waiting,
  }
}
