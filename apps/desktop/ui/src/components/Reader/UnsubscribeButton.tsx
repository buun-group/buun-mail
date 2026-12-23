import { useState } from 'react'
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { openExternal, sendMessage, unsubscribeOneClick } from '../../api/client'
import type { Message, Unsubscribe } from '../../api/types'
import { IconUnsubscribe } from '../../icons'
import { toast } from '../../lib/feedback'
import { domainOf } from '../../lib/sending'
import { Confirm } from '../Confirm/Confirm'
import type { Confirmation } from '../Confirm/Confirm'
import { TipButton } from '../Tooltip/TipButton'

const reason = (cause: unknown): string => (cause instanceof Error ? cause.message : String(cause))

/** Characters that change how text reads without showing: control characters (new lines stay), direction marks, zero-width ones. */
const UNSEEN = /[^\P{Cc}\n]|\p{Bidi_Control}|[\u200b\u2060\ufeff]/gu

/** The sender's words as a person can read them, so what is shown before sending is what is sent. */
const readable = (text: string): string => text.replace(/\r\n?/gu, '\n').replace(UNSEEN, '').trim()

/**
 * Leaves the mailing list a message came from, the quickest way the list allows: one click where it takes a one-click
 * POST (nothing opens), otherwise its unsubscribe page in the browser, otherwise the email it asks for, sent from the
 * address the message came to. The sender wrote that email, so the person sees who gets it and what it says, and
 * nothing is sent until they agree. Shown only when the message says how to leave.
 */
export function UnsubscribeButton({ message, unsubscribe, canSend }: { message: Message; unsubscribe: Unsubscribe; canSend: boolean }): ReactNode {
  const { t } = useTranslation('mail')
  const [done, setDone] = useState(false)
  const [confirming, setConfirming] = useState<Confirmation | null>(null)
  const list = domainOf(message.from)
  const mail = (to: string, subject: string, text: string): void => {
    sendMessage({ from: { name: null, address: message.to }, to: [{ name: null, address: to }], cc: [], bcc: [], subject, text, replyToMessage: null, attachments: [] })
      .then(() => {
        setDone(true)
        toast({ text: t('unsubscribe.mailed'), detail: to, tone: 'done', glyph: IconUnsubscribe })
      })
      .catch((cause: unknown) => toast({ text: t('unsubscribe.failed'), detail: reason(cause), tone: 'problem' }))
  }
  const leave = (): void => {
    if (unsubscribe.oneClick) {
      unsubscribeOneClick(message.id)
        .then(() => {
          setDone(true)
          toast({ text: t('unsubscribe.done'), detail: t('unsubscribe.doneDetail', { list }), tone: 'done', glyph: IconUnsubscribe })
        })
        .catch((cause: unknown) => toast({ text: t('unsubscribe.failed'), detail: reason(cause), tone: 'problem' }))
      return
    }
    if (unsubscribe.web !== null) {
      void openExternal(unsubscribe.web).then(() => toast({ text: t('unsubscribe.opened'), detail: t('unsubscribe.openedDetail', { list }), tone: 'done' }))
      return
    }
    if (unsubscribe.mailTo === null) return
    if (!canSend) {
      void openExternal(`mailto:${unsubscribe.mailTo}?subject=${encodeURIComponent(unsubscribe.mailSubject ?? 'unsubscribe')}`)
      return
    }
    const to = readable(unsubscribe.mailTo)
    const subject = readable(unsubscribe.mailSubject ?? '').replace(/\s+/gu, ' ') || 'unsubscribe'
    const text = readable(unsubscribe.mailBody ?? '')
    setConfirming({
      title: t('unsubscribe.confirm.title'),
      body: t('unsubscribe.confirm.body', { from: message.to }),
      details: [
        { label: t('unsubscribe.confirm.to'), text: to },
        { label: t('unsubscribe.confirm.subject'), text: subject },
        { label: t('unsubscribe.confirm.text'), text: text || t('unsubscribe.confirm.noText') },
      ],
      action: t('unsubscribe.confirm.send'),
      run: () => mail(to, subject, text),
    })
  }
  return (
    <>
      <TipButton tip={t('unsubscribe.tip', { list })} className="sender-check unsubscribe" aria-disabled={done || undefined} onClick={done ? undefined : leave}>
        <IconUnsubscribe aria-hidden="true" />
        <span>{done ? t('unsubscribe.done') : t('unsubscribe.label')}</span>
      </TipButton>
      <Confirm request={confirming} cancelLabel={t('actions.cancel')} onClose={() => setConfirming(null)} />
    </>
  )
}
