import { useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { cancelReminder, cancelScheduled, listReminders, listScheduled, sendScheduledNow } from '../../api/client'
import type { Reminder, ScheduledMessage } from '../../api/types'
import { IconCalendar, IconClose, IconSend, IconSnooze } from '../../icons'
import { toast } from '../../lib/feedback'
import { formatFull } from '../../lib/time'
import { Confirm } from '../Confirm/Confirm'
import type { Confirmation } from '../Confirm/Confirm'
import { TipButton } from '../Tooltip/TipButton'

import './Scheduled.css'
import { Skeleton } from '../Busy/Skeleton'

/** What a message that is not simply waiting says about itself. */
const STATE_WORDS = { sending: 'later.stateSending', unknown: 'later.stateUnknown', sentWithoutCopy: 'later.stateSentWithoutCopy' } as const

const reason = (cause: unknown): string => (cause instanceof Error ? cause.message : String(cause))

/**
 * What is on the clock: messages scheduled to go, each with when, Send now and Cancel (and why its last try failed, or
 * that it may have gone, which asks before sending it again);
 * then sent messages waiting for a reply, each with when you will be reminded and Cancel.
 */
export function ScheduledList(): ReactNode {
  const { t } = useTranslation('mail')
  const [scheduled, setScheduled] = useState<ScheduledMessage[] | null>(null)
  const [reminders, setReminders] = useState<Reminder[]>([])
  const [asking, setAsking] = useState<Confirmation | null>(null)

  useEffect(() => {
    void listScheduled().then(setScheduled)
    void listReminders().then(setReminders)
  }, [])

  const refresh = (): void => void listScheduled().then(setScheduled)
  const sendNow = (item: ScheduledMessage): void => {
    sendScheduledNow(item.id)
      .then((list) => {
        setScheduled(list)
        toast({ text: t('later.sent'), detail: item.subject, tone: 'done', glyph: IconSend })
      })
      .catch((cause: unknown) => {
        // Where it stands may have changed: it may have gone after all.
        refresh()
        toast({ text: t('later.notSent'), detail: reason(cause), tone: 'problem' })
      })
  }

  if (scheduled === null) return <section className="scheduled"><Skeleton rows={3} label={t('later.loading')} /></section>
  return (
    <section className="scheduled" aria-label={t('views.scheduled')}>
      <header className="scheduled__head">
        <IconCalendar aria-hidden="true" />
        <h1>{t('views.scheduled')}</h1>
      </header>
      <h2 className="scheduled__title">{t('later.sending', { count: scheduled.length })}</h2>
      {scheduled.length === 0 ? (
        <p className="scheduled__empty">{t('later.noneSending')}</p>
      ) : (
        <ul className="scheduled__rows">
          {scheduled.map((item) => (
            <li key={item.id} className="scheduled__row">
              <IconSend aria-hidden="true" className="scheduled__glyph" />
              <span className="scheduled__what">
                <span className="scheduled__subject">{item.subject || t('later.noSubject')}</span>
                <span className="scheduled__who">{t('later.toFrom', { to: item.to.join(', '), from: item.from })}</span>
                {item.state !== 'waiting' && <span className="scheduled__problem">{t(STATE_WORDS[item.state])}</span>}
                {item.problem !== null && <span className="scheduled__problem">{item.problem}</span>}
              </span>
              <span className="scheduled__when">{formatFull(item.sendAt)}</span>
              {(item.state === 'waiting' || item.state === 'unknown') && (
                <TipButton
                  tip={t('later.sendNow')}
                  className="scheduled__tool"
                  aria-label={t('later.sendNowLabel', { subject: item.subject })}
                  onClick={() => (item.state === 'unknown' ? setAsking({ title: t('later.again'), body: t('later.againDetail', { subject: item.subject || t('later.noSubject') }), action: t('later.againDo'), run: () => sendNow(item) }) : sendNow(item))}
                >
                  <IconSend aria-hidden="true" />
                </TipButton>
              )}
              {item.state !== 'sending' && (
                <TipButton
                  tip={t(item.state === 'waiting' ? 'later.cancel' : 'later.clear')}
                  className="scheduled__tool"
                  aria-label={t(item.state === 'waiting' ? 'later.cancelLabel' : 'later.clearLabel', { subject: item.subject })}
                  onClick={() => void cancelScheduled(item.id).then(setScheduled, refresh)}
                >
                  <IconClose aria-hidden="true" />
                </TipButton>
              )}
            </li>
          ))}
        </ul>
      )}
      <h2 className="scheduled__title">{t('later.waiting', { count: reminders.length })}</h2>
      {reminders.length === 0 ? (
        <p className="scheduled__empty">{t('later.noneWaiting')}</p>
      ) : (
        <ul className="scheduled__rows">
          {reminders.map((item) => (
            <li key={item.id} className="scheduled__row">
              <IconSnooze aria-hidden="true" className="scheduled__glyph" />
              <span className="scheduled__what">
                <span className="scheduled__subject">{item.subject || t('later.noSubject')}</span>
                <span className="scheduled__who">{t('later.to', { to: item.to })}</span>
              </span>
              <span className="scheduled__when">{t('later.remindAt', { when: formatFull(item.dueAt) })}</span>
              <TipButton tip={t('later.cancel')} className="scheduled__tool" aria-label={t('later.cancelReminder', { subject: item.subject })} onClick={() => void cancelReminder(item.id).then(setReminders)}>
                <IconClose aria-hidden="true" />
              </TipButton>
            </li>
          ))}
        </ul>
      )}
      <Confirm request={asking} cancelLabel={t('later.cancel')} onClose={() => setAsking(null)} />
    </section>
  )
}
