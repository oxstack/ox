package dev.ox.mobile;

import java.util.Locale;

import android.app.Activity;
import android.content.Context;
import android.view.inputmethod.InputMethodManager;
import android.view.inputmethod.InputMethodSubtype;
import android.view.textservice.SentenceSuggestionsInfo;
import android.view.textservice.SpellCheckerSession;
import android.view.textservice.SuggestionsInfo;
import android.view.textservice.TextInfo;
import android.view.textservice.TextServicesManager;

/**
 * Asks the phone's spell checker for a fix for one word typed in a terminal.
 *
 * The checker is the user's choice in Android's settings and can come from
 * another company, or be off. It receives single finished words only, and no
 * answer means that OX offers nothing.
 */
public final class OxSpelling {
    private static SpellCheckerSession session;
    private static String sessionLanguage;

    private OxSpelling() {}

    public static void check(Activity activity, int id, String word) {
        activity.runOnUiThread(() -> {
            SpellCheckerSession checker = session(activity);
            if (checker == null) {
                nativeAnswer(id, null);
                return;
            }
            checker.getSentenceSuggestions(new TextInfo[] {new TextInfo(word, 0, id)}, 1);
        });
    }

    public static void release(Activity activity) {
        activity.runOnUiThread(OxSpelling::close);
    }

    private static void close() {
        if (session != null) session.close();
        session = null;
        sessionLanguage = null;
    }

    /** One session for the keyboard's language, or for the checker's own without one. */
    private static SpellCheckerSession session(Activity activity) {
        String language = keyboardLanguage(activity);
        if (session != null && !session.isSessionDisconnected()
                && language.equals(sessionLanguage)) {
            return session;
        }
        close();
        TextServicesManager services = (TextServicesManager)
                activity.getSystemService(Context.TEXT_SERVICES_MANAGER_SERVICE);
        if (services == null) return null;
        boolean own = language.isEmpty();
        session = services.newSpellCheckerSession(
                null, own ? null : Locale.forLanguageTag(language), new Answers(), own);
        sessionLanguage = language;
        return session;
    }

    private static String keyboardLanguage(Activity activity) {
        InputMethodManager keyboards = (InputMethodManager)
                activity.getSystemService(Context.INPUT_METHOD_SERVICE);
        InputMethodSubtype subtype =
                keyboards == null ? null : keyboards.getCurrentInputMethodSubtype();
        if (subtype == null) return "";
        String tag = subtype.getLanguageTag();
        // Older keyboards name only a locale such as en_US.
        return tag.isEmpty() ? subtype.getLocale().replace('_', '-') : tag;
    }

    private static final class Answers implements SpellCheckerSession.SpellCheckerSessionListener {
        @Override public void onGetSuggestions(SuggestionsInfo[] results) {}

        @Override public void onGetSentenceSuggestions(SentenceSuggestionsInfo[] results) {
            if (results == null) return;
            for (SentenceSuggestionsInfo sentence : results) {
                if (sentence == null || sentence.getSuggestionsCount() == 0) continue;
                SuggestionsInfo word = sentence.getSuggestionsInfoAt(0);
                boolean typo = sentence.getSuggestionsCount() == 1
                        && (word.getSuggestionsAttributes()
                                & SuggestionsInfo.RESULT_ATTR_LOOKS_LIKE_TYPO) != 0
                        && word.getSuggestionsCount() > 0;
                nativeAnswer(word.getSequence(), typo ? word.getSuggestionAt(0) : null);
            }
        }
    }

    private static native void nativeAnswer(int id, String fix);
}
