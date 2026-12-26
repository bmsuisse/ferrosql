#include <stdio.h>
#include <string.h>

#include "ferrosql.h"

int main(void) {
    char *response = ferrosql_transpile(
        "{\"sql\":\"SELECT TOP 1 a FROM t\",\"read\":\"tsql\",\"write\":\"postgres\"}");
    puts(response);
    int failed = strcmp(response, "{\"ok\":[\"SELECT a FROM t LIMIT 1\"]}") != 0;
    ferrosql_free(response);
    return failed;
}
