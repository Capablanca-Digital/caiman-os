/*
 * caiman-pam -- asks PAM, for caiman-api, whether a password is that of an
 * account of this machine.
 *
 * caiman-api is one static executable and cannot load PAM's modules. This
 * small program can: it is linked against the libpam the system has.
 *
 *   caiman-pam check NAME     the password is read from standard input,
 *                             one line; never from the command line,
 *                             which anyone on the machine can read
 *   caiman-pam groups NAME    no password: who they are, if they exist
 *
 * It answers with its exit status, and on 0 prints the account's groups,
 * one name a line:
 *
 *   0  it is theirs (check), or there is such an account (groups)
 *   1  the password is not theirs
 *   2  there is no such account, or it is root's: root does not come in
 *      this way
 *   3  the password is theirs and the system keeps the account out
 *      (expired, locked, not allowed now)
 *   4  PAM could not be asked
 *
 * PAM is asked as the service "caiman" (/etc/pam.d/caiman).
 *
 * Built without PAM's headers, against the library every Debian and
 * Ubuntu has:
 *
 *   cc -O2 -Wall -Wextra -o caiman-pam pam/caiman-pam.c -l:libpam.so.0
 */
#include <grp.h>
#include <pwd.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <unistd.h>

/* What <security/pam_appl.h> says, of the little that is used here. */
struct pam_message { int msg_style; const char *msg; };
struct pam_response { char *resp; int resp_retcode; };
struct pam_conv {
    int (*conv)(int, const struct pam_message **, struct pam_response **, void *);
    void *appdata_ptr;
};
typedef struct pam_handle pam_handle_t;
int pam_start(const char *, const char *, const struct pam_conv *, pam_handle_t **);
int pam_authenticate(pam_handle_t *, int);
int pam_acct_mgmt(pam_handle_t *, int);
int pam_end(pam_handle_t *, int);
#define PAM_SUCCESS 0
#define PAM_PERM_DENIED 6
#define PAM_AUTH_ERR 7
#define PAM_USER_UNKNOWN 10
#define PAM_MAXTRIES 11
#define PAM_NEW_AUTHTOK_REQD 12
#define PAM_ACCT_EXPIRED 13
#define PAM_CONV_ERR 19
#define PAM_BUF_ERR 5
#define PAM_PROMPT_ECHO_OFF 1
#define PAM_PROMPT_ECHO_ON 2
#define PAM_SILENT 0x8000
#define PAM_DISALLOW_NULL_AUTHTOK 0x0001

enum { THEIRS = 0, NOT_THEIRS = 1, NOBODY = 2, KEPT_OUT = 3, NOT_ASKED = 4 };

static char password[1026];

/* Whatever PAM asks for without showing it is the password; nothing else
 * is answered. */
static int answer(int n, const struct pam_message **asked, struct pam_response **given, void *unused) {
    (void)unused;
    if (n <= 0 || n > 32) return PAM_CONV_ERR;
    struct pam_response *all = calloc((size_t)n, sizeof *all);
    if (!all) return PAM_BUF_ERR;
    for (int i = 0; i < n; i++) {
        if (asked[i]->msg_style == PAM_PROMPT_ECHO_OFF) {
            all[i].resp = strdup(password);
            if (!all[i].resp) {
                for (int j = 0; j < i; j++) free(all[j].resp);
                free(all);
                return PAM_BUF_ERR;
            }
        } else if (asked[i]->msg_style == PAM_PROMPT_ECHO_ON) {
            for (int j = 0; j < i; j++) free(all[j].resp);
            free(all);
            return PAM_CONV_ERR;
        }
    }
    *given = all;
    return PAM_SUCCESS;
}

static int say_groups(const struct passwd *who) {
    int n = 64;
    gid_t *ids = malloc((size_t)n * sizeof *ids);
    if (!ids) return NOT_ASKED;
    if (getgrouplist(who->pw_name, who->pw_gid, ids, &n) < 0) {
        gid_t *more = realloc(ids, (size_t)n * sizeof *ids);
        if (!more) { free(ids); return NOT_ASKED; }
        ids = more;
        if (getgrouplist(who->pw_name, who->pw_gid, ids, &n) < 0) { free(ids); return NOT_ASKED; }
    }
    for (int i = 0; i < n; i++) {
        const struct group *g = getgrgid(ids[i]);
        if (g) puts(g->gr_name);
    }
    free(ids);
    return THEIRS;
}

int main(int argc, char **argv) {
    if (argc != 3) return NOT_ASKED;
    int check = strcmp(argv[1], "check") == 0;
    if (!check && strcmp(argv[1], "groups") != 0) return NOT_ASKED;
    const char *name = argv[2];
    if (!*name || strlen(name) > 64) return NOBODY;

    const struct passwd *found = getpwnam(name);
    if (!found || found->pw_uid == 0) return NOBODY;
    /* getpwnam's answer is overwritten by the next call: keep what is needed. */
    struct passwd who = *found;
    char kept[66];
    snprintf(kept, sizeof kept, "%s", found->pw_name);
    who.pw_name = kept;

    if (check) {
        if (!fgets(password, sizeof password, stdin)) return NOT_ASKED;
        size_t len = strcspn(password, "\r\n");
        password[len] = 0;
        if (len == 0) return NOT_THEIRS;

        struct pam_conv conv = { answer, NULL };
        pam_handle_t *pam = NULL;
        if (pam_start("caiman", who.pw_name, &conv, &pam) != PAM_SUCCESS) return NOT_ASKED;
        int said = pam_authenticate(pam, PAM_SILENT | PAM_DISALLOW_NULL_AUTHTOK);
        int result;
        if (said == PAM_SUCCESS) {
            said = pam_acct_mgmt(pam, PAM_SILENT);
            result = said == PAM_SUCCESS ? THEIRS
                   : (said == PAM_ACCT_EXPIRED || said == PAM_NEW_AUTHTOK_REQD || said == PAM_PERM_DENIED || said == PAM_AUTH_ERR) ? KEPT_OUT
                   : NOT_ASKED;
        } else if (said == PAM_AUTH_ERR || said == PAM_USER_UNKNOWN || said == PAM_MAXTRIES || said == PAM_PERM_DENIED) {
            result = NOT_THEIRS;
        } else {
            result = NOT_ASKED;
        }
        pam_end(pam, said);
        memset(password, 0, sizeof password);
        if (result != THEIRS) return result;
    } else {
        /* No password to check: only whether the node would let them in. */
        struct pam_conv conv = { answer, NULL };
        pam_handle_t *pam = NULL;
        if (pam_start("caiman", who.pw_name, &conv, &pam) != PAM_SUCCESS) return NOT_ASKED;
        int said = pam_acct_mgmt(pam, PAM_SILENT);
        pam_end(pam, said);
        if (said == PAM_ACCT_EXPIRED || said == PAM_NEW_AUTHTOK_REQD || said == PAM_PERM_DENIED || said == PAM_AUTH_ERR) return KEPT_OUT;
        if (said != PAM_SUCCESS) return NOT_ASKED;
    }
    return say_groups(&who);
}
