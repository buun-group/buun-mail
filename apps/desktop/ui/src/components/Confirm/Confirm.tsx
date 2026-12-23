import { useEffect, useId, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { createPortal } from 'react-dom'

import './Confirm.css'
import { cancelSmoothly, closeDialog } from '../../lib/motion'

export interface Confirmation {
  title: string
  body: string
  /** What exactly will be done, in named parts shown in full, such as the words of an email about to be sent. */
  details?: { label: string; text: string }[]
  /** The words on the button that does it, such as "Delete forever". */
  action: string
  run: () => void
}

/**
 * Asks before something that cannot be undone. A modal dialog: Escape or Cancel keeps things as they are, and focus
 * starts on Cancel so Enter alone never deletes.
 */
export function Confirm({ request, cancelLabel, onClose }: { request: Confirmation | null; cancelLabel: string; onClose: () => void }): ReactNode {
  const dialog = useRef<HTMLDialogElement | null>(null)
  const cancel = useRef<HTMLButtonElement | null>(null)
  // Several can be on the page (one per kind of question), so each names its own title and body.
  const id = useId()
  // The last question stays drawn while the dialog fades out after it is answered.
  const [shown, setShown] = useState(request)
  if (request !== null && request !== shown) setShown(request)

  useEffect(() => {
    const element = dialog.current
    if (element === null) return
    if (request !== null && !element.open) {
      element.showModal()
      cancel.current?.focus()
    }
    if (request === null && element.open) closeDialog(element)
  }, [request])

  // Drawn at the top of the page wherever it is used, so a parent's layout (a flex bar, a grid list) never shapes it.
  return createPortal(
    <dialog ref={dialog} className="confirm" aria-labelledby={`${id}-title`} aria-describedby={`${id}-body`} onClose={onClose} onCancel={cancelSmoothly}>
      {shown !== null && (
        <>
          <h2 id={`${id}-title`}>{shown.title}</h2>
          <p id={`${id}-body`}>{shown.body}</p>
          {shown.details !== undefined && (
            // Takes focus so long words scroll with the keyboard.
            // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
            <dl className="confirm__details" tabIndex={0}>
              {shown.details.map((part) => (
                <div key={part.label}>
                  <dt>{part.label}</dt>
                  <dd>{part.text}</dd>
                </div>
              ))}
            </dl>
          )}
          <div className="confirm__actions">
            <button ref={cancel} type="button" className="confirm__button" onClick={() => closeDialog(dialog.current)}>
              {cancelLabel}
            </button>
            <button
              type="button"
              className="confirm__button confirm__button--danger"
              onClick={() => {
                shown.run()
                closeDialog(dialog.current)
              }}
            >
              {shown.action}
            </button>
          </div>
        </>
      )}
    </dialog>,
    document.body,
  )
}
