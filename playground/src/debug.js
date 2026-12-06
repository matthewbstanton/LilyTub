// Visual debugging aids, as in Frescobaldi's Layout Control: LilyPond
// code that the page has LilyTub include before the score (through
// -dinclude-settings), so that they need no change to the source.

/** The colours of \voiceOne to \voiceFour (and of the voices of
 * `<< … \\ … >>`, which get the same settings). */
const VOICE_COLORS = ["0.85 0.1 0.1", "0.1 0.35 0.9", "0.1 0.6 0.2", "0.75 0.2 0.75"]

const VOICE_GROBS = [
  "NoteHead", "Stem", "Flag", "Beam", "Dots", "Rest", "MultiMeasureRest", "Accidental", "Script",
  "Slur", "PhrasingSlur", "Tie", "TupletBracket", "TupletNumber",
]

/** Colours the grobs of polyphonic voices: replaces the procedures that
 * make the settings of \voiceOne … \voiceFour and of the voices of
 * `<< … \\ … >>` (the latter looks them up when it is used), and defines
 * the commands again, since they were made before this is included. */
const VOICE_CODE = String.raw`#(let* ((lily (resolve-module '(lily)))
        (set-props (module-ref lily 'make-voice-props-set))
        (revert-props (module-ref lily 'make-voice-props-revert))
        (colors (vector ${VOICE_COLORS.map((rgb) => `(rgb-color ${rgb})`).join(" ")}))
        (grobs '(${VOICE_GROBS.join(" ")})))
   (module-set! lily 'make-voice-props-set
     (lambda (n)
       (make-sequential-music
        (cons (set-props n)
              (map (lambda (grob)
                     (make-grob-property-set grob 'color (vector-ref colors (modulo n 4))))
                   grobs)))))
   (module-set! lily 'make-voice-props-revert
     (lambda ()
       (make-sequential-music
        (cons (revert-props)
              (map (lambda (grob) (make-grob-property-revert grob 'color)) grobs))))))
voiceOne   = #(context-spec-music (make-voice-props-set 0) 'Voice)
voiceTwo   = #(context-spec-music (make-voice-props-set 1) 'Voice)
voiceThree = #(context-spec-music (make-voice-props-set 2) 'Voice)
voiceFour  = #(context-spec-music (make-voice-props-set 3) 'Voice)
oneVoice   = #(context-spec-music (make-voice-props-revert) 'Voice)
`

const scoreOverrides = (overrides) =>
  `\\layout {\n  \\context {\n    \\Score\n${overrides.map((o) => `    \\override ${o}\n`).join("")}  }\n}\n`

/** The aids, in the order the menu shows them. */
export const DEBUG_OPTIONS = [
  {
    key: "skylines",
    label: "Skylines",
    title: "Show the outlines that LilyPond keeps grobs and systems apart by (-ddebug-skylines)",
    code: "#(ly:set-option 'debug-skylines #t)\n",
  },
  {
    key: "control-points",
    label: "Control points",
    title: "Show the Bézier control points of slurs and ties, for \\shape",
    code: scoreOverrides(
      ["Slur", "PhrasingSlur", "Tie", "LaissezVibrerTie", "RepeatTie"].map((g) => `${g}.show-control-points = ##t`),
    ),
  },
  {
    key: "voices",
    label: "Voice colours",
    title: "Colour the voices of \\voiceOne (red), \\voiceTwo (blue), \\voiceThree (green), \\voiceFour (purple) and << … \\\\ … >>",
    code: VOICE_CODE,
  },
  {
    key: "columns",
    label: "Paper columns",
    title: "Show the paper columns with their numbers, moments and springs",
    code: scoreOverrides([
      "PaperColumn.stencil = #ly:paper-column::print",
      "NonMusicalPaperColumn.stencil = #ly:paper-column::print",
    ]),
  },
  {
    key: "spacing",
    label: "Vertical spacing",
    title: "Annotate the page with the vertical spacing variables and their values (annotate-spacing)",
    code: "\\paper { annotate-spacing = ##t }\n",
  },
]

/** The LilyPond code for the aids whose keys are in `keys`. */
export function debugSettings(keys) {
  return DEBUG_OPTIONS.filter(({ key }) => keys.includes(key))
    .map(({ code }) => code)
    .join("")
}
