// Plays any score with articulate.ly, which turns ornaments (trills,
// mordents, turns, pralls), staccato, tenuto, slurs, rall. and the like into
// what a player would play: LilyPond code that the page has LilyTub include
// before the score (through -dinclude-settings), so that it needs no change
// to the source.
//
// Each score with a \midi block is split, as it is added to its book, into
// a score of its other output definitions, with the music as written, and
// a score of its \midi blocks with the music through \articulate, so that
// the pages are engraved as without it.  A copy is articulated, since
// \articulate changes the music it is given.  The order of the scores with
// pages and that of the MIDI files stay as they were, and since
// \articulate unfolds no repeats, the MIDI file keeps the timing of the
// pages (but for the tempo changes of rall., which its tempo map has).
//
// A score whose music the file put through \articulate itself is left as
// it is: articulated twice, its notes would be shortened twice.  Each
// \articulate the file can call, this one or that of its own
// \include "articulate.ly", is replaced by one that marks the music it
// returns (with a music property, kept by the copies made of the music of
// a variable).  The file's own is replaced once the module is next changed
// (Guile tells the observers of a module before a definition takes
// effect), which articulate.ly does after defining it.

import { lilypondLanguage } from "codemirror-lang-lilypond"

export const ARTICULATE_CODE = String.raw`\include "articulate.ly"
#(let ((articulate (ly:parser-lookup 'articulate))
       (marking #f))
   (define (mark! module)
     (let ((current (module-ref module 'articulate #f)))
       (if (and (ly:music-function? current) (not (eq? current marking)))
           (begin
             (set! marking
                   (define-music-function (music) (ly:music?)
                     (let ((result (current music)))
                       (ly:music-set-property! result 'lilytub-articulated #t)
                       result)))
             (module-define! module 'articulate marking)))))
   (define (articulated? music)
     (or (eq? (ly:music-property music 'lilytub-articulated) #t)
         (let ((element (ly:music-property music 'element)))
           (and (ly:music? element) (articulated? element)))
         (any articulated? (ly:music-property music 'elements))))
   ;; The music of a score has been through toplevel-music-functions,
   ;; whose precompute-music-length sets the length of each expression,
   ;; but \articulate, written for the music as it is parsed, changes
   ;; durations without updating it.  So the lengths that can be computed
   ;; again, from a length callback or from the duration, are unset first.
   (define (unset-lengths! music)
     (music-map (lambda (m)
                  (if (or (procedure? (ly:music-property m 'length-callback))
                          (ly:duration? (ly:music-property m 'duration)))
                      (ly:music-set-property! m 'length '()))
                  m)
                music))
   (define (midi-def? def)
     (eq? (ly:output-def-lookup def 'output-def-kind) 'midi))
   (define (make-score music defs header)
     (let ((score (ly:make-score music)))
       (for-each (lambda (def) (ly:score-add-output-def! score def)) defs)
       (if (module? header) (ly:score-set-header! score header))
       score))
   (define (split score)
     (let* ((defs (ly:score-output-defs score))
            (midi (filter midi-def? defs))
            (others (remove midi-def? defs))
            (music (ly:score-music score))
            (header (ly:score-header score)))
       (if (or (null? midi) (ly:score-error? score) (not (ly:music? music))
               (articulated? music))
           (list score)
           (append
            (if (null? others) '() (list (make-score music others header)))
            (list (make-score (articulate (unset-lengths! (ly:music-deep-copy music))) midi header))))))
   (for-each
    (lambda (name)
      (let ((handler (ly:parser-lookup name)))
        (ly:parser-define! name
          (lambda args
            (let ((score (last args))
                  (book (drop-right args 1)))
              (if (ly:score? score)
                  (for-each (lambda (part) (apply handler (append book (list part))))
                            (split score))
                  (apply handler args)))))))
    '(toplevel-score-handler book-score-handler bookpart-score-handler))
   (mark! (current-module))
   (module-observe (current-module) mark!))
`

/** Whether `source` puts music through \articulate itself: then it decides
 * what is articulated, and the page includes nothing.  Read from the
 * editor's syntax tree (`tree`, the editor's own if given, which it keeps
 * up to date as the text is edited), which tells commands from comments,
 * strings and Scheme code. */
export function usesArticulate(source, tree = lilypondLanguage.parser.parse(source)) {
  let found = false
  tree.iterate({
    enter: (node) => {
      if (found) return false
      if (node.name === "CommandName" && source.slice(node.from, node.to) === "\\articulate") found = true
    },
  })
  return found
}
